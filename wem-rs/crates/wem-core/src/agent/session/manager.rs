//! SessionManager — 会话装载/卸载 + 事件追加 + AgentRuntime 生命周期
//!
//! 设计要点（见 docs/02-chat-session-model.md）：
//! - 惰性物化：create_session 只建内存态；首条用户消息 append 时才落盘
//!   （物化配置从 Session 的无锁快照读——append 回调是 sync 的，不能碰 tokio Mutex）
//! - 冷启动：daemon 重启后不预装载任何会话；load_session 按需从事件流派生
//! - 事件追加：append_session_event 纯 DB 操作（唯一写入路径），内存派生缓存由
//!   AgentLoop（async 侧）自行维护
//! - 崩溃修复：with_db 时合成未闭合的 loop_end(interrupted)

use std::sync::Arc;

use dashmap::DashMap;
use tokio::sync::{broadcast, Mutex};

use wem_protocol::context::ContextPolicy;
use wem_protocol::event::{AgentEvent, AgentState};
use wem_protocol::session::{AgentConfig, SessionSummary};

use super::events::SessionEvent;
use super::{RosterEntry, SessionRoster};
use crate::agent::runtime::AgentRuntime;
use crate::repo::Db;

/// MVP 主 agent 的固定 actor 标识（多 agent 落地后换真实 agent id）
pub const MAIN_ACTOR: &str = "main";
/// 用户参与者的固定 actor 标识
pub const USER_ACTOR: &str = "user";

/// 会话（运行期对象）：一个会话在内存里的代表，持身份、归属、agent 运行时与通信管道。
/// 数据侧在 session_events / sessions 表（唯一真相），集合与生命周期在 SessionManager。
/// 字段 runtime 不绑"主"——AgentRuntime 主/子同型，子 agent 的注册挂 sub_agents
pub struct Session {
    /// 会话 id（与 SessionManager 的 map key 同值）
    pub id: String,
    /// 工作空间归属（None = 全局助手会话，不进项目列表）
    pub workspace: Option<String>,
    /// 会话级生命周期令牌：destroy 时取消，本会话全部 agent（含子 agent）
    /// 的后台维护任务挂它。住这里而非 AgentRuntime——每个 agent 若各自
    /// new 一个，destroy 只取消了主 agent 的，子 agent 的取消不到
    pub session_cancel: tokio_util::sync::CancellationToken,
    runtime: Arc<Mutex<AgentRuntime>>,
    /// 物化时的主 agent 配置快照（无锁读：sync 的 append 回调要用来落盘会话索引）
    config_snapshot: AgentConfig,
    /// 事件广播：直接访问，无需锁（subscribe 不该阻塞）
    event_tx: broadcast::Sender<AgentEvent>,
}

impl Session {
    /// agent 运行时句柄（调用方自己 lock；主 agent 现住这里）
    pub fn runtime(&self) -> Arc<Mutex<AgentRuntime>> {
        self.runtime.clone()
    }

    /// 事件通道（订阅本会话的实时事件）
    pub fn event_sender(&self) -> broadcast::Sender<AgentEvent> {
        self.event_tx.clone()
    }

    /// 会话全景的内存部分：主 agent + 子 agent 注册表。
    /// 后台 bash 的登记在表里，调用方补齐（见 hub.session_roster）
    pub async fn roster(&self) -> SessionRoster {
        let rt = self.runtime.lock().await;
        let status = format!("{:?}", rt.state).to_lowercase();
        // 子 agent 注册表挂主 runtime（克隆句柄后锁外遍历）
        let sub_agents = rt.sub_agents.clone();
        drop(rt);
        SessionRoster {
            main_agent: RosterEntry {
                id: "main".to_string(),
                summary: status.clone(),
                status,
            },
            sub_agents: sub_agents.iter().map(|e| RosterEntry {
                id: e.key().clone(),
                summary: e.value().summary.clone(),
                status: format!("{:?}", e.value().status).to_lowercase(),
            }).collect(),
            background_bash: Vec::new(),
        }
    }

    /// 从配置派生工作空间归属：全局助手不归项目（None），
    /// 其余取规范化后的 working_dir（空串视为无归属）
    fn derive_workspace(config: &AgentConfig) -> Option<String> {
        if config.is_global {
            return None;
        }
        let ws = config.working_dir.to_string_lossy().into_owned();
        if ws.is_empty() { None } else { Some(ws) }
    }
}

pub struct SessionManager {
    sessions: DashMap<String, Arc<Session>>,
    db: Option<Db>,
    /// 上下文策略全局默认（AgentConfig.context_policy 按 agent 覆盖）
    global_policy: ContextPolicy,
    /// 全局事件汇聚通道：各会话的泵把 per-session 事件带 session_id 转发进来。
    /// daemon 每连接一个转发任务订阅它——事件推送与连接解耦，客户端断线
    /// 重连后新连接自动接上流（per-session 通道本身不动，AgentLoop 无感知）
    all_events_tx: broadcast::Sender<(String, Option<String>, AgentEvent)>,
}

impl SessionManager {
    pub fn new() -> Self {
        let (all_events_tx, _) = broadcast::channel(1024);
        Self { sessions: DashMap::new(), db: None, global_policy: ContextPolicy::default(), all_events_tx }
    }

    /// 带 DB 构造（daemon）：启动时修复未闭合 loop，不做任何预装载（冷启动）。
    /// global_policy 来自 wem.json [agent].context_policy（全局默认，AgentConfig 可覆盖）。
    pub fn with_db(db: Db, global_policy: ContextPolicy) -> Self {
        crate::repo::session_repo::repair_unclosed_turns(&db);
        let (all_events_tx, _) = broadcast::channel(1024);
        Self { sessions: DashMap::new(), db: Some(db), global_policy, all_events_tx }
    }

    /// 订阅全部会话的事件流（daemon 每连接转发任务用；元素 = session_id + 事件）
    pub fn subscribe_all_events(&self) -> broadcast::Receiver<(String, Option<String>, AgentEvent)> {
        self.all_events_tx.subscribe()
    }

    /// 会话事件泵：per-agent 通道 → 全局汇聚通道（带 session_id + agent_id）。
    /// 主 agent 与每个子 agent 各一个泵；通道关闭时泵自行结束。
    /// agent_id：None = 主 agent，Some(id) = 子 agent（客户端按它过滤）
    fn spawn_event_pump(
        &self,
        session_id: &str,
        agent_id: Option<String>,
        session_tx: &broadcast::Sender<AgentEvent>,
    ) {
        let mut rx = session_tx.subscribe();
        let global = self.all_events_tx.clone();
        let session_id = session_id.to_string();
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ev) => { let _ = global.send((session_id.clone(), agent_id.clone(), ev)); }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }

    /// 新建会话：纯内存 + 预留 id（不落盘；首条用户消息才物化）。
    /// 默认成员：user + 一个主 agent（带能力配置，随事件流持久化）。
    pub fn create_session(&self, config: AgentConfig) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        // 全局助手：归属 NULL（不进项目列表），锚点强制 ~/.wem/workspace
        // （首次创建即落盘；请求方传的 working_dir 对助手无意义，忽略）
        let mut config = config;
        if config.is_global {
            let ws = wem_protocol::project::assistant_workspace();
            let _ = std::fs::create_dir_all(&ws);
            config.working_dir = ws;
        }
        let workspace = Session::derive_workspace(&config);
        let session_cancel = tokio_util::sync::CancellationToken::new();
        let runtime = AgentRuntime::new(
            id.clone(), config.clone(), &self.global_policy, Vec::new(), session_cancel.clone(),
        );
        let (event_tx, _) = broadcast::channel(256);
        self.spawn_event_pump(&id, None, &event_tx);
        self.sessions.insert(id.clone(), Arc::new(Session {
            id: id.clone(),
            workspace,
            session_cancel,
            runtime: Arc::new(Mutex::new(runtime)),
            config_snapshot: config,
            event_tx,
        }));
        id
    }

    /// 惰性装载：DB 有此会话且不在内存 → 重放事件流恢复 → 驻留。
    /// 已活跃直接成功；DB 无此会话返回 false。返回存在性（bool）——
    /// 消息投影在主 agent 的 ContextManager 里，要内容走
    /// runtime.context_manager / hub.session_messages
    pub fn load_session(&self, id: &str) -> bool {
        if self.sessions.contains_key(id) {
            return true;
        }
        let Some(db) = self.db.as_ref() else { return false };
        let conn = crate::repo::init::lock_db(db);
        if !crate::repo::session_repo::exists(&conn, id).unwrap_or(false) {
            return false;
        }
        // 从事件流恢复主 agent 配置（meta）；workspace 由物化侧从
        // config_snapshot 推导，运行期用 working_dir，无需单独恢复
        let events = crate::repo::session_repo::load_events(&conn, id).ok();
        let mut main_config: Option<AgentConfig> = None;
        if let Some(events) = &events {
            for r in events {
                if let SessionEvent::Meta { main_agent, .. } = &r.event {
                    main_config = Some(main_agent.clone());
                }
            }
        }
        // 重放产物（视图 + 来源），失败按空上下文走（坏流不阻断装载）
        let viewed = crate::repo::session_repo::derive_messages(&conn, id)
            .unwrap_or_default();
        drop(conn);

        let config = main_config.unwrap_or_default();
        let workspace = Session::derive_workspace(&config);
        let session_cancel = tokio_util::sync::CancellationToken::new();
        // 重放产物经构造喂给管理器（内存上下文的拥有者）
        let runtime = AgentRuntime::new(
            id.to_string(), config.clone(), &self.global_policy, viewed, session_cancel.clone(),
        );
        let (event_tx, _) = broadcast::channel(256);
        self.spawn_event_pump(id, None, &event_tx);
        self.sessions.insert(id.to_string(), Arc::new(Session {
            id: id.to_string(),
            workspace,
            session_cancel,
            runtime: Arc::new(Mutex::new(runtime)),
            config_snapshot: config,
            event_tx,
        }));
        tracing::info!("会话 {id} 惰性装载完成");
        true
    }

    /// 取会话对象（Arc 共享；调用方跨 await 持有安全）
    pub fn get_session(&self, id: &str) -> Option<Arc<Session>> {
        self.sessions.get(id).map(|e| e.clone())
    }

    /// 全部活跃会话句柄（子 agent 空闲扫描等后台任务遍历用）
    pub(crate) fn all_sessions(&self) -> Vec<Arc<Session>> {
        self.sessions.iter().map(|e| e.value().clone()).collect()
    }

    /// 取主 agent 运行时（便利转发，等价 get_session(id)?.runtime()）
    pub fn get_runtime(&self, id: &str) -> Option<Arc<Mutex<AgentRuntime>>> {
        self.sessions.get(id).map(|e| e.runtime())
    }

    /// 取事件通道（便利转发，等价 get_session(id)?.event_sender()）
    pub fn get_event_sender(&self, id: &str) -> Option<broadcast::Sender<AgentEvent>> {
        self.sessions.get(id).map(|e| e.event_sender())
    }

    /// 为子 agent 起事件泵（通道 → 全局汇聚，带 agent_id）。
    /// hub 的 spawn_sub_agent 用；主 agent 的泵在 create/load 里起
    pub(crate) fn spawn_sub_agent_event_pump(
        &self,
        session_id: &str,
        agent_id: &str,
        agent_tx: &broadcast::Sender<AgentEvent>,
    ) {
        self.spawn_event_pump(session_id, Some(agent_id.to_string()), agent_tx);
    }

    /// DB 句柄（子 agent 存档 persist 用；无 DB 场景 None）
    pub(crate) fn db(&self) -> Option<Db> {
        self.db.clone()
    }

    /// 全局上下文策略（子 agent 构造 ContextManager 用）
    pub(crate) fn global_policy(&self) -> &ContextPolicy {
        &self.global_policy
    }

    /// 追加事件（唯一写入路径，纯 DB 操作；内存派生缓存由 AgentLoop async 侧维护）：
    /// - 会话未物化（DB 无索引行）且事件为用户消息 → 先物化（索引行 + 成员 + meta）
    /// - message 事件同步维护索引行计数与 title
    pub fn append_session_event(&self, session_id: &str, actor: &str, event: SessionEvent) {
        let Some(ref db) = self.db else { return };
        let now = crate::util::now_iso();
        let conn = crate::repo::init::lock_db(db);

        let is_user_message = matches!(
            (&event, actor),
            (SessionEvent::Message { message, .. }, USER_ACTOR) if message.role == wem_protocol::message::Role::User
        );
        if is_user_message
            && !crate::repo::session_repo::exists(&conn, session_id).unwrap_or(false)
        {
            // 物化配置从无锁快照读（sync 上下文不能碰 tokio Mutex）
            let entry = self.sessions.get(session_id);
            let Some(active) = entry else { return };
            if let Err(e) = crate::repo::session_repo::materialize(
                &conn, session_id, active.workspace.as_deref(), &active.config_snapshot, &now,
            ) {
                tracing::warn!("物化会话失败: {e}");
                return;
            }
        }
        if let Err(e) = crate::repo::session_repo::append(&conn, session_id, Some(actor), &event, &now) {
            tracing::warn!("追加会话事件失败: {e}");
        }
    }

    /// 销毁会话：先取消运行中的 loop 与后台维护任务，再卸载内存 + 删 DB
    pub fn destroy_session(&self, id: &str) -> bool {
        if let Some(entry) = self.sessions.get(id) {
            // 会话级令牌：一次取消全体 agent（主 + 子）的后台维护任务——
            // 子 agent 各持同一令牌的 clone，不用逐个找
            entry.session_cancel.cancel();
            // 主 agent 的轮级令牌 + 名下子 agent 的各轮级令牌逐个取消
            // （注册表挂主 runtime；克隆句柄后锁外遍历）。
            // 不取消子 loop 会继续跑完烧 token，且落定时会话已亡
            if let Ok(rt) = entry.runtime.try_lock() {
                rt.cancel.cancel();
                let subs = rt.sub_agents.clone();
                drop(rt);
                for sub in subs.iter() {
                    if sub.value().status == AgentState::Running
                        && let Some(rt) = sub.value().runtime.as_ref()
                            && let Ok(srt) = rt.try_lock() {
                                srt.cancel.cancel();
                            }
                }
            }
        }
        let removed = self.sessions.remove(id).is_some();
        if removed
            && let Some(ref db) = self.db {
                let conn = crate::repo::init::lock_db(db);
                if let Err(e) = crate::repo::session_repo::delete_session(&conn, id) {
                    tracing::warn!("删除会话记录失败: {e}");
                }
                drop(conn);
                // 子 agent 的登记与存档连带删（会话没了，两者都是孤儿数据）
                crate::repo::agent_repo::delete_by_session(db, id);
            }
        removed
    }

    /// 会话摘要列表（DB 索引行；workspace 过滤：None=全部）
    pub fn list_session_summaries(&self, workspace: Option<&str>) -> Vec<SessionSummary> {
        let Some(ref db) = self.db else { return Vec::new() };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::list_session_summaries(&conn, workspace).unwrap_or_default()
    }

    /// 项目聚合列表（projects.list）
    pub fn list_projects(&self) -> Vec<wem_protocol::project::ChatRoom> {
        let Some(ref db) = self.db else { return Vec::new() };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::list_projects(&conn).unwrap_or_default()
    }
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}

// Tests

#[cfg(test)]
mod tests {
    use super::*;

    /// 全局助手创建分流：workspace 归 NULL、锚点强制 ~/.wem/workspace（目录落盘）；
    /// 项目会话维持 workspace 派生不变
    #[tokio::test]
    async fn global_session_branches_workspace_and_anchor() {
        let mgr = SessionManager::new();

        // 助手：请求方 even 带了 working_dir 也被忽略（锚点由 daemon 统一决定）
        let req = wem_protocol::session::CreateSessionRequest {
            global: Some(true),
            working_dir: Some("C:/somewhere/else".into()),
            ..Default::default()
        };
        let id = mgr.create_session(req.into());

        let runtime = mgr.get_runtime(&id).unwrap();
        let rt = runtime.lock().await;
        assert!(rt.config.is_global);
        assert_eq!(rt.config.working_dir, wem_protocol::project::assistant_workspace());
        drop(rt);
        // 锚点目录确实落盘
        assert!(wem_protocol::project::assistant_workspace().is_dir());

        // 对照：项目会话 working_dir 正常保留
        let proj = mgr.create_session(AgentConfig {
            working_dir: std::path::PathBuf::from("."),
            ..Default::default()
        });
        let proj_rt = mgr.get_runtime(&proj).unwrap();
        let pr = proj_rt.lock().await;
        assert!(!pr.config.working_dir.as_os_str().is_empty());
    }

    #[tokio::test]
    async fn event_pump_aggregates_and_exits_with_room() {
        let mgr = SessionManager::new();
        let a = mgr.create_session(AgentConfig::default());
        let b = mgr.create_session(AgentConfig::default());
        let mut all = mgr.subscribe_all_events();

        mgr.get_event_sender(&a).unwrap().send(AgentEvent::RunSettled).unwrap();
        mgr.get_event_sender(&b).unwrap().send(AgentEvent::TextDelta { text: "x".into() }).unwrap();

        let (room_a, _, _) = all.recv().await.unwrap();
        let (room_b, _, _) = all.recv().await.unwrap();
        assert!(room_a == a || room_a == b);
        assert_ne!(room_a, room_b);

        // 销毁 a：per-session 通道关闭，泵退出（用事件探针验证 a 不再投递）
        mgr.destroy_session(&a);
        mgr.get_event_sender(&b).unwrap().send(AgentEvent::RunSettled).unwrap();
        let (session, _, _) = tokio::time::timeout(std::time::Duration::from_secs(1), all.recv())
            .await
            .expect("b 的泵仍在投递")
            .unwrap();
        assert_eq!(session, b);
    }
}
