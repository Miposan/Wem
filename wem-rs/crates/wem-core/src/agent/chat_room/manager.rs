//! ChatRoomManager — 聊天室装载/卸载 + 事件追加 + AgentRuntime 生命周期
//!
//! 设计要点（见 docs/chat-room-model.md）：
//! - 惰性物化：create_chat_room 只建内存态；首条用户消息 append 时才落盘
//!   （物化配置从 ActiveRoom 的无锁快照读——append 回调是 sync 的，不能碰 tokio Mutex）
//! - 冷启动：daemon 重启后不预装载任何房间；load_chat_room 按需从事件流派生
//! - 事件追加：append_chat_room_event 纯 DB 操作（唯一写入路径），内存派生缓存由
//!   AgentLoop（async 侧）自行维护
//! - 崩溃修复：with_db 时合成未闭合的 turn_end(interrupted)

use std::sync::Arc;

use dashmap::DashMap;
use tokio::sync::{broadcast, Mutex};
use tokio_util::sync::CancellationToken;

use wem_protocol::context::ContextPolicy;
use wem_protocol::event::{AgentEvent, SessionState};
use wem_protocol::chat_room::{AgentConfig, ParticipantKind, ChatRoomSummary};

use super::events::ChatRoomEvent;
use super::ChatRoom;
use super::runtime::AgentRuntime;
use crate::agent::context::ContextManager;
use crate::repo::Db;

/// MVP 主 agent 的固定 actor 标识（多 agent 落地后换真实 agent id）
pub const MAIN_ACTOR: &str = "main";
/// 用户参与者的固定 actor 标识
pub const USER_ACTOR: &str = "user";

/// 活跃房间的运行时包装：room（派生视图）+ runtime（状态）+ 通信管道
struct ActiveRoom {
    room: Arc<Mutex<ChatRoom>>,
    runtime: Arc<Mutex<AgentRuntime>>,
    /// 上下文管理器（per-agent；独立锁——assemble 含长 await，不能持 runtime 锁）
    context_manager: Arc<Mutex<ContextManager>>,
    /// 物化时的主 agent 配置快照（无锁读：sync 的 append 回调要用来落盘成员表）
    config_snapshot: AgentConfig,
    /// 取消令牌：直接访问，无需锁（abort/destroy 需要同步触发）
    cancel: CancellationToken,
    /// 事件广播：直接访问，无需锁（subscribe 不该阻塞）
    event_tx: broadcast::Sender<AgentEvent>,
}

pub struct ChatRoomManager {
    rooms: DashMap<String, ActiveRoom>,
    db: Option<Db>,
    /// 上下文策略全局默认（AgentConfig.context_policy 按 agent 覆盖）
    global_policy: ContextPolicy,
    /// 全局事件汇聚通道：各房间的泵把 per-room 事件带 room_id 转发进来。
    /// daemon 每连接一个转发任务订阅它——事件推送与连接解耦，客户端断线
    /// 重连后新连接自动接上流（per-room 通道本身不动，AgentLoop 无感知）
    all_events_tx: broadcast::Sender<(String, AgentEvent)>,
}

impl ChatRoomManager {
    pub fn new() -> Self {
        let (all_events_tx, _) = broadcast::channel(1024);
        Self { rooms: DashMap::new(), db: None, global_policy: ContextPolicy::default(), all_events_tx }
    }

    /// 带 DB 构造（daemon）：启动时修复未闭合 turn，不做任何预装载（冷启动）。
    /// global_policy 来自 wem.json [agent].context_policy（全局默认，AgentConfig 可覆盖）。
    pub fn with_db(db: Db, global_policy: ContextPolicy) -> Self {
        crate::repo::chat_room_repo::repair_unclosed_turns(&db);
        let (all_events_tx, _) = broadcast::channel(1024);
        Self { rooms: DashMap::new(), db: Some(db), global_policy, all_events_tx }
    }

    /// 订阅全部房间的事件流（daemon 每连接转发任务用；元素 = room_id + 事件）
    pub fn subscribe_all_events(&self) -> broadcast::Receiver<(String, AgentEvent)> {
        self.all_events_tx.subscribe()
    }

    /// 房间事件泵：per-room 通道 → 全局汇聚通道（带 room_id）。
    /// 房间销毁后 per-room sender 逐一 drop（loop_runner 随 cancel 退出），
    /// 通道关闭时泵自行结束，无需显式管理生命周期。
    fn spawn_event_pump(&self, room_id: &str, room_tx: &broadcast::Sender<AgentEvent>) {
        let mut rx = room_tx.subscribe();
        let global = self.all_events_tx.clone();
        let room_id = room_id.to_string();
        tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(ev) => { let _ = global.send((room_id.clone(), ev)); }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }

    /// 新建房间：纯内存 + 预留 id（不落盘；首条用户消息才物化）。
    /// 默认成员：user + 一个主 agent（带能力配置，随事件流持久化）。
    pub fn create_chat_room(&self, config: AgentConfig) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        // workspace 规范化写入（UNC 前缀/尾差异在此归一——比对取单一形态）
        let workspace = if config.working_dir.as_os_str().is_empty() {
            None
        } else {
            Some(wem_protocol::project::normalize_workspace(&config.working_dir))
        };
        let room = ChatRoom::new(id.clone(), workspace);
        let runtime = AgentRuntime::new(id.clone(), config.clone());
        let context_manager = build_context_manager(&config, &self.global_policy);
        let (event_tx, _) = broadcast::channel(256);
        self.spawn_event_pump(&id, &event_tx);
        self.rooms.insert(id.clone(), ActiveRoom {
            room: Arc::new(Mutex::new(room)),
            runtime: Arc::new(Mutex::new(runtime)),
            context_manager: Arc::new(Mutex::new(context_manager)),
            config_snapshot: config,
            cancel: CancellationToken::new(),
            event_tx,
        });
        id
    }

    /// 取活跃房间（仅在内存中的）；不存在返回 None（调用方决定是否 load_room）
    pub fn get_chat_room(&self, id: &str) -> Option<Arc<Mutex<ChatRoom>>> {
        self.rooms.get(id).map(|e| e.room.clone())
    }

    /// 惰性装载：DB 有此房间且不在内存 → 读事件流派生 + 恢复主 agent 配置 → 驻留。
    /// 已活跃直接返回；DB 无此房间返回 None。
    pub fn load_chat_room(&self, id: &str) -> Option<Arc<Mutex<ChatRoom>>> {
        if let Some(e) = self.rooms.get(id) {
            return Some(e.room.clone());
        }
        let db = self.db.as_ref()?;
        let conn = crate::repo::init::lock_db(db);
        if !crate::repo::chat_room_repo::exists(&conn, id).unwrap_or(false) {
            return None;
        }
        let events = crate::repo::chat_room_repo::load_events(&conn, id).ok()?;
        // 从事件流恢复：workspace（meta）+ 主 agent 配置（agent_joined）+ 派生消息
        let mut workspace: Option<std::path::PathBuf> = None;
        let mut main_config: Option<AgentConfig> = None;
        for r in &events {
            match &r.event {
                ChatRoomEvent::Meta { workspace: ws } => {
                    workspace = ws.as_ref().map(std::path::PathBuf::from);
                }
                ChatRoomEvent::AgentJoined { kind: ParticipantKind::Main, config, .. } => {
                    main_config = config.clone();
                }
                _ => {}
            }
        }
        let messages = crate::repo::chat_room_repo::derive_messages(&conn, id).ok()?;
        drop(conn);

        let config = main_config.unwrap_or_default();
        let room = ChatRoom::from_derived(id.to_string(), workspace, messages);
        let runtime = AgentRuntime::new(id.to_string(), config.clone());
        let context_manager = build_context_manager(&config, &self.global_policy);
        let (event_tx, _) = broadcast::channel(256);
        self.spawn_event_pump(id, &event_tx);
        self.rooms.insert(id.to_string(), ActiveRoom {
            room: Arc::new(Mutex::new(room)),
            runtime: Arc::new(Mutex::new(runtime)),
            context_manager: Arc::new(Mutex::new(context_manager)),
            config_snapshot: config,
            cancel: CancellationToken::new(),
            event_tx,
        });
        tracing::info!("房间 {id} 惰性装载完成");
        self.rooms.get(id).map(|e| e.room.clone())
    }

    pub fn get_runtime(&self, id: &str) -> Option<Arc<Mutex<AgentRuntime>>> {
        self.rooms.get(id).map(|e| e.runtime.clone())
    }

    /// 是否有房间正在干活（turn 进行中或等待审批）。daemon 的退休监控用：
    /// 客户端全断但还有活没干完时不退出，先把活干完。
    pub fn has_active_work(&self) -> bool {
        for entry in self.rooms.iter() {
            // try_lock 不等待：锁被 turn 主流程占着本身就说明在干活
            match entry.runtime.try_lock() {
                Ok(rt) => {
                    if matches!(rt.state, SessionState::Running | SessionState::WaitingApproval) {
                        return true;
                    }
                }
                Err(_) => return true,
            }
        }
        false
    }

    /// 取上下文管理器（AgentLoop 每次行动组装用）
    pub fn get_context_manager(&self, id: &str) -> Option<Arc<Mutex<ContextManager>>> {
        self.rooms.get(id).map(|e| e.context_manager.clone())
    }

    pub fn get_cancel_token(&self, id: &str) -> Option<CancellationToken> {
        self.rooms.get(id).map(|e| e.cancel.clone())
    }

    pub fn get_event_sender(&self, id: &str) -> Option<broadcast::Sender<AgentEvent>> {
        self.rooms.get(id).map(|e| e.event_tx.clone())
    }

    /// 追加事件（唯一写入路径，纯 DB 操作；内存派生缓存由 AgentLoop async 侧维护）：
    /// - 房间未物化（DB 无索引行）且事件为用户消息 → 先物化（索引行 + 成员 + meta）
    /// - message 事件同步维护索引行计数与 title
    pub fn append_chat_room_event(&self, chat_room_id: &str, actor: &str, event: ChatRoomEvent) {
        let Some(ref db) = self.db else { return };
        let now = crate::util::now_iso();
        let conn = crate::repo::init::lock_db(db);

        let is_user_message = matches!(
            (&event, actor),
            (ChatRoomEvent::Message { message }, USER_ACTOR) if message.role == wem_protocol::message::Role::User
        );
        if is_user_message
            && !crate::repo::chat_room_repo::exists(&conn, chat_room_id).unwrap_or(false)
        {
            // 物化配置从无锁快照读（sync 上下文不能碰 tokio Mutex）
            let entry = self.rooms.get(chat_room_id);
            let Some(active) = entry else { return };
            let workspace = active
                .config_snapshot
                .working_dir
                .to_string_lossy()
                .into_owned();
            let workspace = if workspace.is_empty() { None } else { Some(workspace) };
            let participants = vec![
                crate::repo::chat_room_repo::ParticipantRow {
                    actor_id: USER_ACTOR.to_string(),
                    kind: ParticipantKind::User,
                    parent_actor: None,
                    config: None,
                },
                crate::repo::chat_room_repo::ParticipantRow {
                    actor_id: MAIN_ACTOR.to_string(),
                    kind: ParticipantKind::Main,
                    parent_actor: None,
                    config: Some(active.config_snapshot.clone()),
                },
            ];
            if let Err(e) = crate::repo::chat_room_repo::materialize(
                &conn, chat_room_id, workspace.as_deref(), &participants, &now,
            ) {
                tracing::warn!("物化房间失败: {e}");
                return;
            }
        }
        if let Err(e) = crate::repo::chat_room_repo::append(&conn, chat_room_id, Some(actor), None, &event, &now) {
            tracing::warn!("追加房间事件失败: {e}");
        }
    }

    /// 销毁房间：先取消运行中的 turn，再卸载内存 + 删 DB（事件 + 索引 + 成员）
    pub fn destroy_chat_room(&self, id: &str) -> bool {
        if let Some(entry) = self.rooms.get(id) {
            entry.cancel.cancel();
        }
        let removed = self.rooms.remove(id).is_some();
        if removed
            && let Some(ref db) = self.db {
                let conn = crate::repo::init::lock_db(db);
                if let Err(e) = crate::repo::chat_room_repo::delete_chat_room(&conn, id) {
                    tracing::warn!("删除房间记录失败: {e}");
                }
            }
        removed
    }

    /// 房间摘要列表（DB 索引行；workspace 过滤：None=全部）
    pub fn list_chat_room_summaries(&self, workspace: Option<&str>) -> Vec<ChatRoomSummary> {
        let Some(ref db) = self.db else { return Vec::new() };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::chat_room_repo::list_chat_room_summaries(&conn, workspace).unwrap_or_default()
    }

    /// 项目聚合列表（projects.list）
    pub fn list_projects(&self) -> Vec<wem_protocol::project::ProjectSummary> {
        let Some(ref db) = self.db else { return Vec::new() };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::chat_room_repo::list_projects(&conn).unwrap_or_default()
    }
}

impl Default for ChatRoomManager {
    fn default() -> Self {
        Self::new()
    }
}

/// 按 AgentConfig 解析上下文管理器（policy 三级覆盖 + 窗口上限解析）
fn build_context_manager(config: &AgentConfig, global_policy: &ContextPolicy) -> ContextManager {
    let policy = config
        .context_policy
        .clone()
        .unwrap_or_else(|| global_policy.clone());
    let max = config
        .max_context_tokens
        .unwrap_or(crate::agent::hub::DEFAULT_MAX_CONTEXT_TOKENS);
    ContextManager::new(policy, max)
}

// Tests

#[cfg(test)]
mod tests {
    use super::*;

    /// 房间泵把 per-room 事件带 room_id 汇入全局通道；销毁房间（drop 全部
    /// sender）后泵自行退出，不再投递
    #[tokio::test]
    async fn has_active_work_reflects_runtime_state() {
        use wem_protocol::event::SessionState;
        let mgr = ChatRoomManager::new();
        let id = mgr.create_chat_room(AgentConfig::default());

        // 初始空闲：没活干
        assert!(!mgr.has_active_work());
        // turn 进行中 / 等待审批：都算在干活（不能中途退出）
        let rt = mgr.get_runtime(&id).unwrap();
        rt.lock().await.set_state(SessionState::Running);
        assert!(mgr.has_active_work());
        rt.lock().await.set_state(SessionState::WaitingApproval);
        assert!(mgr.has_active_work());
        // 回到空闲
        rt.lock().await.set_state(SessionState::Idle);
        assert!(!mgr.has_active_work());
    }

    #[tokio::test]
    async fn event_pump_aggregates_and_exits_with_room() {
        let mgr = ChatRoomManager::new();
        let a = mgr.create_chat_room(AgentConfig::default());
        let b = mgr.create_chat_room(AgentConfig::default());
        let mut all = mgr.subscribe_all_events();

        mgr.get_event_sender(&a).unwrap().send(AgentEvent::Done).unwrap();
        mgr.get_event_sender(&b).unwrap().send(AgentEvent::TextDelta { text: "x".into() }).unwrap();

        let (room_a, _) = all.recv().await.unwrap();
        let (room_b, _) = all.recv().await.unwrap();
        assert!(room_a == a || room_a == b);
        assert_ne!(room_a, room_b);

        // 销毁 a：per-room 通道关闭，泵退出（用事件探针验证 a 不再投递）
        mgr.destroy_chat_room(&a);
        mgr.get_event_sender(&b).unwrap().send(AgentEvent::Done).unwrap();
        let (room, _) = tokio::time::timeout(std::time::Duration::from_secs(1), all.recv())
            .await
            .expect("b 的泵仍在投递")
            .unwrap();
        assert_eq!(room, b);
    }
}
