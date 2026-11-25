//! SessionManager — 会话表 + 装配点 + 全局资源与全局操作
//!
//! 本文件是 SessionManager 概念的全部，按分栏组织：
//! - 会话表与生命周期：create / load（惰性装载）/ get / destroy / list
//! - 装配：构造 SessionDeps 与 Session 私有执行资源
//! - 全局操作：reload_config / list_models / stats
//! - 对外服务窗口：RPC / 直连的会话级入口（load + get + 转发的一行壳）
//!
//! 会话自己的事 Session 答（session.rs）；监听循环在 watchers.rs（独立函数）、
//! 工具回调路由在 control.rs。设计要点：
//! - 创建写入 agents 当前状态；列表索引行等首条用户消息才物化
//! - 冷启动：daemon 重启后不预装载任何会话；load_session 按需从消息历史派生
//! - 崩溃中断：轮次边界不写日志，按消息序列尾部推断

use std::sync::Arc;

use dashmap::DashMap;
use tokio::sync::{Mutex, broadcast};

use wem_protocol::agent::config::{AgentConfig, main_agent_key};
use wem_protocol::agent::context::ContextLimits;
use wem_protocol::agent::context::UserContext;
use wem_protocol::agent::permission::ApprovalDecision;
use wem_protocol::agent::session::SessionSummary;
use wem_protocol::agent::snapshot::TaskOutputResult;

use wem_protocol::config::Config;

use super::catalog::SessionCatalog;
use super::control::SessionControl;
use super::session::Session;
use super::session_deps::SessionDeps;
use super::types::{
    ReloadSummary, ResolvePermissionError, SnapshotError, StartChatError, UpdateContextError,
};
use crate::agent::event_stream::AgentEventStream;
use crate::agent::runtime::AgentRuntime;
use crate::agent::runtime::resources::ExecutionResources;

/// SessionManager 从全局配置接收的运行参数。
#[derive(Debug, Clone)]
pub struct SessionManagerConfig {
    pub global_policy: wem_protocol::agent::context::ContextPolicy,
    pub context_limits: ContextLimits,
    pub max_sub_agents: usize,
    pub idle_timeout_secs: u64,
}

impl Default for SessionManagerConfig {
    fn default() -> Self {
        Self {
            global_policy: wem_protocol::agent::context::ContextPolicy::default(),
            context_limits: ContextLimits::default(),
            max_sub_agents: 10,
            idle_timeout_secs: 300,
        }
    }
}

impl From<&wem_protocol::config::AgentSettings> for SessionManagerConfig {
    fn from(settings: &wem_protocol::config::AgentSettings) -> Self {
        Self {
            global_policy: settings.context_policy.clone(),
            context_limits: settings.context_limits,
            max_sub_agents: settings.max_sub_agents,
            idle_timeout_secs: settings.idle_timeout_secs,
        }
    }
}

pub struct SessionManager {
    /// 全部活跃会话（与 SessionControl / watchers 共享句柄）
    catalog: SessionCatalog,
    /// 每个 session id 一把生命周期互斥门：load / unload / destroy 三件事
    /// 在同一门内串行（并发惰性装载不重复重投输入、销毁不与装载交错）。
    /// 门按参与者计数，最后一个离开者删除表项——表项不能随会话生命周期
    /// 长期驻留，否则退休判定会被历史 id 永久占用。
    session_gates: Arc<DashMap<String, Arc<SessionGate>>>,
    /// 正在门内做装载 / 卸载 / 销毁事务的 id 数量。退休判定看计数而不是
    /// 门表是否非空——空表是常态，计数归零才代表没有生命周期事务在途。
    gates_active: Arc<std::sync::atomic::AtomicUsize>,
    /// 执行上下文：装配源（create/load 注入 Session）+ 全局操作的数据面
    deps: SessionDeps,
}

/// 会话生命周期互斥门（load / unload / destroy 共用）。
struct SessionGate {
    lock: tokio::sync::Mutex<()>,
    users: std::sync::atomic::AtomicUsize,
}

impl SessionGate {
    fn new() -> Self {
        Self {
            lock: tokio::sync::Mutex::new(()),
            users: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

/// 会话门参与票：持有者参与同一个 session 的生命周期串行化，Drop 时撤销
/// 参与计数；最后一个参与者负责摘除门表项。
struct SessionTicket {
    gates: Arc<DashMap<String, Arc<SessionGate>>>,
    active: Arc<std::sync::atomic::AtomicUsize>,
    id: String,
    gate: Arc<SessionGate>,
}

impl SessionTicket {
    async fn lock(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.gate.lock.lock().await
    }
}

impl Drop for SessionTicket {
    fn drop(&mut self) {
        self.gate
            .users
            .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
        self.active
            .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
        // users 的递减与摘表必须让 entry 分片锁做线性化：若新的参与者已在
        // 取得门之后递增 users，remove_if 会看到非零而保留表项。
        self.gates.remove_if(&self.id, |_, gate| {
            std::sync::Arc::ptr_eq(gate, &self.gate)
                && gate.users.load(std::sync::atomic::Ordering::Acquire) == 0
        });
    }
}

impl SessionManager {
    pub(crate) fn commands(&self) -> super::commands::SessionCommandService<'_> {
        super::commands::SessionCommandService::new(self)
    }

    /// 无 DB 构造（测试/内存）：空配置
    pub fn new() -> Self {
        Self::assemble(
            None,
            SessionManagerConfig::default(),
            crate::agent::provider::ModelRegistry::empty(),
            crate::agent::tools::ToolRegistry::new(),
            crate::agent::hooks::HookEngine::new(Vec::new()),
        )
    }

    /// 带 DB + 配置构造（daemon）：启动时修复未闭合 loop，不做预装载（冷启动）。
    /// global_policy 来自 wem.json [agent].context_policy；registry/tools/hooks
    /// 是起执行的全局资源，一并归装配源
    pub fn with_db(
        db: crate::repo::Db,
        config: SessionManagerConfig,
        registry: crate::agent::provider::ModelRegistry,
        tools: crate::agent::tools::ToolRegistry,
        hooks: crate::agent::hooks::HookEngine,
    ) -> Self {
        Self::assemble(Some(db), config, registry, tools, hooks)
    }

    fn assemble(
        db: Option<crate::repo::Db>,
        config: SessionManagerConfig,
        registry: crate::agent::provider::ModelRegistry,
        tools: crate::agent::tools::ToolRegistry,
        hooks: crate::agent::hooks::HookEngine,
    ) -> Self {
        let catalog = SessionCatalog::new();
        // 会话域的 agent 工具在装配期注册：构造时捕获控制回调，
        // 不经 ToolContext——工具系统对子 agent 的知识为零。
        // 注册必须发生在 registry 被 Arc 共享之前
        let control: Arc<dyn super::agent_tools::AgentControl> =
            Arc::new(SessionControl(catalog.shared_map()));
        super::agent_tools::register_agent_tools(&tools, control);
        let deps = SessionDeps {
            db,
            models: Arc::new(std::sync::RwLock::new(registry)),
            tools: Arc::new(tools),
            hooks: Arc::new(std::sync::RwLock::new(hooks)),
            stats: Arc::new(crate::agent::stats::AgentStats::new()),
            global_policy: config.global_policy,
            context_limits: Arc::new(std::sync::RwLock::new(config.context_limits)),
            max_sub_agents: Arc::new(std::sync::RwLock::new(config.max_sub_agents)),
            idle_timeout_secs: Arc::new(std::sync::RwLock::new(config.idle_timeout_secs)),
        };
        Self {
            catalog,
            session_gates: Arc::new(DashMap::new()),
            gates_active: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            deps,
        }
    }

    // ─── 会话表句柄（watchers / control 并发访问用）──────────

    /// 会话表共享句柄
    pub fn sessions_map(&self) -> Arc<DashMap<String, Arc<Session>>> {
        self.catalog.shared_map()
    }

    /// 子 Agent 空闲休眠阈值（热重载共享）。
    pub fn sub_agent_idle_timeout(&self) -> Arc<std::sync::RwLock<u64>> {
        self.deps.idle_timeout_secs.clone()
    }

    /// 全局工具池。MCP 等外部来源运行期刷新时复用同一个句柄。
    pub fn tool_registry(&self) -> Arc<crate::agent::tools::ToolRegistry> {
        self.deps.tools.clone()
    }

    // ─── 会话表与生命周期 ────────────────────────────────────

    /// 新建会话：分配 id，并在 agents 表写 main 当前状态与配置；
    /// 列表索引行等首条用户消息才物化。
    /// 默认成员：user + 一个主 agent（带能力配置，随消息历史持久化）
    pub fn create_session(&self, config: AgentConfig) -> Result<String, String> {
        let id = uuid::Uuid::new_v4().to_string();
        // 全局助手：归属 NULL（不进文件夹列表），锚点强制 ~/.wem/workspace
        //（首次创建即落盘；请求方传的 working_dir 对助手无意义，忽略）
        let mut config = config;
        // allowed_tools 保留为筛选策略；每个 Step 再与工具箱解析成 AgentToolSet。
        if config.is_global {
            let ws = wem_protocol::folder::assistant_working_dir();
            std::fs::create_dir_all(&ws).map_err(|e| format!("创建全局助手工作目录失败：{e}"))?;
            config.working_dir = ws;
        }
        let main_agent_id = main_agent_key(&id);
        if let Some(db) = self.deps.db.as_ref() {
            crate::repo::agent_repo::insert_main(db, &main_agent_id, &id, &config)
                .map_err(|e| format!("保存主 Agent 配置失败：{e}"))?;
        }
        self.assemble_session(id.clone(), config, Vec::new());
        Ok(id)
    }

    /// 装配会话（create/load 共用）：配置规整后的 AgentConfig + 重放产物 →
    /// 建 runtime + 起事件转发 + 入表
    fn assemble_session(
        &self,
        id: String,
        config: AgentConfig,
        viewed: Vec<wem_protocol::agent::message::Message>,
    ) {
        let folder = Session::derive_folder(&config);
        let session_cancel = tokio_util::sync::CancellationToken::new();
        let main_agent_id = main_agent_key(&id);
        // 每个 Session 自己拥有事件和元数据通道；daemon 只能显式订阅。
        let event_tx = AgentEventStream::new(id.clone(), crate::agent::sessions::MAIN_ACTOR);
        let (metadata_tx, _) = broadcast::channel(64);
        let execution = Arc::new(ExecutionResources::for_session(
            self.deps.db.clone(),
            id.clone(),
            metadata_tx.clone(),
        ));
        let deps = self.deps.runtime_deps(
            event_tx.clone(),
            self.deps.main_persist_fn(main_agent_id.clone(), id.clone()),
            self.deps
                .main_input_persist_fn(main_agent_id.clone(), id.clone()),
            execution.clone(),
        );
        let main_runtime = Arc::new(Mutex::new(AgentRuntime::new(
            config.clone(),
            &self.deps.global_policy,
            viewed,
            session_cancel.clone(),
            deps,
        )));
        let session = Arc::new(Session::new(super::session::SessionInit {
            id: id.clone(),
            folder,
            session_cancel,
            main_runtime,
            event_tx,
            metadata_tx,
            execution,
            deps: self.deps.clone(),
        }));
        session.start_task_notifications();
        session.watch_tool_changes();
        self.catalog.insert(id, session);
    }

    /// 惰性装载：DB 有此会话且不在内存 → 重放消息历史恢复 → 驻留。
    /// 已活跃直接成功；DB 无此会话返回 false。消息投影在主 agent 的
    /// ContextManager 里，要内容走 agent_history / agent_snapshot
    pub async fn load_session(&self, id: &str) -> bool {
        if self
            .get_session(id)
            .is_some_and(|session| !session.is_closing())
        {
            return true;
        }
        let ticket = self.begin_session_gate(id);
        let _gate_guard = ticket.lock().await;
        if let Some(session) = self.get_session(id) {
            return !session.is_closing();
        }
        self.load_session_locked(id)
    }

    /// 会话门内的事务体。调用方负责持有本次 `SessionTicket` 的互斥锁；
    /// 事务的所有提前返回都由 ticket 的 Drop 收口。
    fn load_session_locked(&self, id: &str) -> bool {
        let Some(db) = self.deps.db.as_ref() else {
            return false;
        };
        let conn = crate::repo::init::lock_db(db);
        // 索引行存在（正常）或有消息历史（孤儿：创建后从未发消息、索引行缺）都
        // 装载；孤儿顺带补物化——重启后的 /resume 从此够得到它
        let indexed = crate::repo::session_repo::exists(&conn, id).unwrap_or(false);
        let main_agent_id = main_agent_key(id);
        let has_config = crate::repo::agent_repo::exists_conn(&conn, &main_agent_id);
        let orphan = !indexed
            && (has_config || crate::repo::session_repo::has_messages(&conn, &main_agent_id));
        if !indexed && !orphan {
            return false;
        }
        if orphan
            && let Err(error) = crate::repo::session_repo::materialize(
                &conn,
                &main_agent_id,
                id,
                &crate::util::now_iso(),
            )
        {
            // 物化失败不阻断装载（会话本体可用），但索引行仍缺——留痕：
            // 重启后 /resume 依旧看不到它，排查至少有迹可循
            tracing::warn!(session = %id, %error, "孤儿会话索引物化失败：装载继续，列表暂缺此会话");
        }
        drop(conn);
        // 恢复 = 从表实例化：当前配置表恢复配置；日志派生失败时拒绝装载，
        // 不把坏流伪装成空会话
        let history = self.deps.main_agent_message_log(&main_agent_id, id);
        let snapshot_store = crate::agent::snapshots::SnapshotStore::new(id);
        let pending_restore = match snapshot_store.pending_restore() {
            Ok(intent) => intent,
            Err(error) => {
                tracing::error!(session = %id, %error, "恢复意向不可读，拒绝装载会话");
                return false;
            }
        };
        if let Some(intent) = pending_restore {
            let committed =
                match history.rewind_committed_after(intent.target_seq, intent.before_seq) {
                    Ok(committed) => committed,
                    Err(error) => {
                        tracing::error!(
                            session = %id,
                            %error,
                            "恢复未完成的回退前无法确认日志状态"
                        );
                        return false;
                    }
                };
            if let Err(error) = snapshot_store.recover_restore(committed) {
                tracing::error!(session = %id, %error, "恢复未完成的回退失败");
                return false;
            }
        }
        let mut viewed = match history.effective_messages() {
            Ok(viewed) => viewed,
            Err(error) => {
                tracing::error!(session = %id, %error, "装载会话：消息历史损坏");
                return false;
            }
        };
        // 崩溃恢复重投：读取账本、写消息、更新索引、销账在同一事务里完成。
        match history.claim_pending_queued_inputs(id) {
            Ok(messages) => viewed.extend(messages),
            Err(error) => {
                tracing::warn!(session = %id, %error, "装载会话：转正排队输入失败");
                return false;
            }
        }
        let config = self
            .deps
            .db
            .as_ref()
            .and_then(|db| crate::repo::agent_repo::get_config(db, &main_agent_id))
            .unwrap_or_default();
        let (background_rows, agent_rows) = if let Some(db) = self.deps.db.as_ref() {
            let background_rows = match crate::repo::background_repo::list_by_session(db, id) {
                Ok(rows) => rows,
                Err(error) => {
                    tracing::error!(session = %id, %error, "装载会话：读取后台任务失败");
                    return false;
                }
            };
            let agent_rows = match crate::repo::agent_repo::list_by_session(db, id) {
                Ok(rows) => rows,
                Err(error) => {
                    tracing::error!(session = %id, %error, "装载会话：读取子 agent 登记失败");
                    return false;
                }
            };
            (background_rows, agent_rows)
        } else {
            (Vec::new(), Vec::new())
        };
        self.assemble_session(id.to_string(), config, viewed);
        let Some(session) = self.get_session(id) else {
            return false;
        };
        session
            .execution
            .background
            .restore_history(&background_rows);
        // 恢复子 agent 登记：DB 里该会话的登记行以休眠态入成员表（不建
        // runtime——唤醒时从执行流重放重建）。不做这步的话重启后模型
        // 看不到自己名下的子 agent，cancel / release / 派活全部失败
        {
            let agents_map = session.sub_agents_map();
            for row in agent_rows {
                if row.kind != "sub" || row.status == "released" {
                    continue;
                }
                if agents_map.contains_key(&row.id) {
                    continue;
                }
                agents_map.insert(
                    row.id.clone(),
                    Arc::new(Mutex::new(crate::agent::sessions::session::AgentEntry {
                        runtime: None,
                        name: row.name,
                        summary: row.summary,
                        event_tx: AgentEventStream::new(id, row.id.clone()),
                        last_active: std::time::Instant::now(),
                        run: None,
                        transition: None,
                    })),
                );
            }
        }
        tracing::info!("会话 {id} 惰性装载完成");
        true
    }

    /// 参与某个 id 的会话门。users 在持有 DashMap entry 时递增，与
    /// SessionTicket::drop 的 remove_if 共用分片锁，避免“旧门已摘、新门
    /// 已创建但旧等待者仍在跑”的重复装载窗口。
    fn begin_session_gate(&self, id: &str) -> SessionTicket {
        let gate = {
            let entry = self
                .session_gates
                .entry(id.to_string())
                .or_insert_with(|| Arc::new(SessionGate::new()));
            entry
                .users
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            self.gates_active
                .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            Arc::clone(entry.value())
        };
        SessionTicket {
            gates: self.session_gates.clone(),
            active: self.gates_active.clone(),
            id: id.to_string(),
            gate,
        }
    }

    /// 取会话对象（Arc 共享；调用方跨 await 持有安全）
    pub fn get_session(&self, id: &str) -> Option<Arc<Session>> {
        self.catalog.get(id)
    }

    /// daemon 退休判定：装载中或任一已装载会话仍有活跃工作时保持在线。
    pub async fn has_active_work(&self) -> bool {
        if self.gates_active.load(std::sync::atomic::Ordering::Acquire) > 0 {
            return true;
        }
        let sessions = self.catalog.list();
        for session in sessions {
            if session.has_active_work() {
                return true;
            }
            if !session.can_unload().await {
                return true;
            }
        }
        false
    }

    /// daemon 退休前调用：为每个仍在跑后台任务的会话落一条中断说明。
    /// 退休即进程退出，任务监视随之消失——不写这条，模型下一轮只会看到
    /// interrupted 状态位，却不知道任务为什么没了。返回写入的任务总数。
    pub fn note_interrupted_tasks(&self) -> usize {
        self.catalog
            .list()
            .iter()
            .map(|session| session.note_tasks_interrupted_by_retirement())
            .sum()
    }

    /// 销毁会话：热会话先关闭入口、取消执行，并等待真实 Run 任务释放读租约；
    /// 取得生命周期写租约后才提交“删 DB + 删内存 + 删数据目录”。冷会话没有
    /// 运行期对象可等待，直接在同一会话门内删除持久事实。
    /// 子 agent 的对话记录（agent_messages 里键 = agent_id 的行）一并删——
    /// 它们只被成员表引用，会话亡了就是无主数据。
    pub async fn destroy_session(&self, id: &str) -> bool {
        let ticket = self.begin_session_gate(id);
        let _gate = ticket.lock().await;
        match self.get_session(id) {
            Some(session) => self.destroy_loaded_session(session).await,
            None => self.destroy_persistent_session(id),
        }
    }

    async fn destroy_loaded_session(&self, session: Arc<Session>) -> bool {
        let id = session.id.clone();
        let main_agent_id = main_agent_key(&id);
        let mut agent_ids = vec![main_agent_id];
        if !session.begin_closing() && !session.is_closing() {
            return false;
        }
        session.stop_task_notifications();
        session.session_cancel.cancel();
        session.runtime().lock().await.cancel.cancel();
        let sub_entries: Vec<_> = session
            .sub_agents_map()
            .iter()
            .map(|e| e.key().clone())
            .collect();
        agent_ids.extend(sub_entries);
        let sub_entries: Vec<_> = session
            .sub_agents_map()
            .iter()
            .map(|entry| entry.value().clone())
            .collect();
        for entry in sub_entries {
            if let Some(runtime) = entry.lock().await.runtime.clone() {
                runtime.lock().await.cancel.cancel();
            }
        }
        // 此处等待的是实际执行任务持有的读租约，不是启动 API 的调用栈。
        // 取消只发出退出信号；写租约返回即表示 loop 与 DoneCallback 都已结束。
        // 与 unload 同一条纪律：写锁只用来排干在途读者，拿到即释放。
        // 持锁 await shutdown() 会让之后每个读者（通知循环、投递、派活）
        // 永久排不上队——公平锁下写者优先，读者会被饿死
        let closing = session.wait_closed().await;
        drop(closing);
        session.execution.background.shutdown().await;
        // 任务登记行由 Session 资源一起释放。
        if let Some(db) = self.deps.db.as_ref() {
            match crate::repo::agent_repo::list_by_session(db, &id) {
                Ok(rows) => agent_ids.extend(rows.into_iter().map(|row| row.id)),
                Err(error) => {
                    tracing::error!(session = %id, %error, "会话销毁：读取子 agent 登记失败");
                    return false;
                }
            }
        }
        agent_ids.sort();
        agent_ids.dedup();

        let mut facts_deleted = true;
        if let Some(db) = self.deps.db.as_ref() {
            let conn = crate::repo::init::lock_db(db);
            if let Err(error) =
                crate::repo::session_repo::delete_session_facts(&conn, &id, &agent_ids)
            {
                tracing::error!(session = %id, %error, "会话事实删除失败，内存实例仍会摘除");
                facts_deleted = false;
            }
        }
        // 删除失败也要摘除内存实例：此时它已 closing、令牌已取消、后台已 shutdown，
        // 留在表里就是僵尸（装载被拒、投递无门，用户只能反复点销毁）。摘掉之后
        // 重试销毁会走冷路径 destroy_persistent_session，把残留事实再删一次
        let removed = self
            .catalog
            .remove_if(&id, |_, current| std::sync::Arc::ptr_eq(current, &session))
            .is_some();
        // 事实没删干净时保留数据目录：消息与工具产物还在引用它
        if removed && facts_deleted {
            remove_session_data_dir(&id);
        }
        removed && facts_deleted
    }

    /// 冷会话销毁：没有 runtime / 任务表可取消，但事件流、agent_inputs、
    /// agents、background_tasks 与 sessions 索引仍是持久事实，必须原子删除。
    fn destroy_persistent_session(&self, id: &str) -> bool {
        let Some(db) = self.deps.db.as_ref() else {
            return false;
        };
        let main_agent_id = main_agent_key(id);
        let rows = match crate::repo::agent_repo::list_by_session(db, id) {
            Ok(rows) => rows,
            Err(error) => {
                tracing::error!(session = %id, %error, "冷会话销毁：读取子 agent 登记失败");
                return false;
            }
        };
        let has_agents = !rows.is_empty();
        let has_background = match crate::repo::background_repo::list_by_session(db, id) {
            Ok(rows) => !rows.is_empty(),
            Err(error) => {
                tracing::error!(session = %id, %error, "冷会话销毁：读取后台任务失败");
                return false;
            }
        };
        let mut agent_ids: Vec<String> = rows.into_iter().map(|row| row.id).collect();
        agent_ids.push(main_agent_id.clone());
        agent_ids.sort();
        agent_ids.dedup();
        let conn = crate::repo::init::lock_db(db);
        let indexed = crate::repo::session_repo::exists(&conn, id).unwrap_or(false);
        let has_main = crate::repo::agent_repo::exists_conn(&conn, &main_agent_id);
        let has_messages = crate::repo::session_repo::has_messages(&conn, &main_agent_id);
        if !indexed && !has_main && !has_messages && !has_agents && !has_background {
            return false;
        }
        if let Err(error) = crate::repo::session_repo::delete_session_facts(&conn, id, &agent_ids) {
            tracing::error!(session = %id, %error, "冷会话事实删除失败");
            return false;
        }
        drop(conn);
        remove_session_data_dir(id);
        true
    }

    // ─── 信息查询（DB 索引行）────────────────────────────────

    /// 会话摘要列表（DB 索引行；folder 过滤：None=全部）
    pub fn list_session_summaries(&self, folder: Option<&str>) -> Vec<SessionSummary> {
        let Some(db) = self.deps.db.as_ref() else {
            return Vec::new();
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::list_session_summaries(&conn, folder).unwrap_or_default()
    }

    /// 文件夹聚合列表（folders.list）
    pub fn list_folders(&self) -> Vec<wem_protocol::folder::FolderSummary> {
        let Some(db) = self.deps.db.as_ref() else {
            return Vec::new();
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::list_folders(&conn).unwrap_or_default()
    }

    // ─── 全局操作 ────────────────────────────────────────────

    /// 热重载 agent 配置：读配置 → 重建 providers/registry/hooks → 全部成功才提交。
    /// 两阶段提交：全局配置快照与 registry/hooks 同批替换——任一步失败全部保留旧态
    ///（避免「全局新配置 + 运行时旧状态」的分裂）。生效语义：下一轮执行
    ///（正在跑的不中断）。配置文件的读取是 daemon 的职责，core 不自己读。
    /// 经 SessionDeps 的共享句柄替换——全部 Session 立即可见
    pub fn reload_config(&self, cfg: &Config) -> Result<ReloadSummary, String> {
        let registry = crate::agent::endpoints::build_registry(&cfg.agent)?;
        let summary = ReloadSummary {
            default_model: registry.default_model().to_string(),
            default_provider: registry
                .default_entry()
                .map(|e| e.info.id.clone())
                .unwrap_or_default(),
            provider_count: registry.provider_count(),
            max_tokens: cfg.agent.max_tokens,
        };
        let hooks = crate::agent::hooks::HookEngine::new(cfg.agent.hooks.clone());
        // 提交阶段（构建全成之后才开始动状态）
        *self.deps.models.write().unwrap_or_else(|e| e.into_inner()) = registry;
        *self.deps.hooks.write().unwrap_or_else(|e| e.into_inner()) = hooks;
        *self
            .deps
            .max_sub_agents
            .write()
            .unwrap_or_else(|e| e.into_inner()) = cfg.agent.max_sub_agents;
        *self
            .deps
            .idle_timeout_secs
            .write()
            .unwrap_or_else(|e| e.into_inner()) = cfg.agent.idle_timeout_secs;
        *self
            .deps
            .context_limits
            .write()
            .unwrap_or_else(|e| e.into_inner()) = cfg.agent.context_limits;
        Ok(summary)
    }

    pub fn list_models(&self) -> Vec<String> {
        self.deps
            .models
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .list_models()
    }

    pub fn default_model(&self) -> String {
        self.deps
            .models
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .default_model()
            .to_string()
    }

    pub fn stats(&self) -> crate::agent::stats::StatsSnapshot {
        self.deps.stats.snapshot()
    }

    // ─── 对外服务窗口（RPC / 直连的会话级入口，一行转发壳）──

    pub async fn start_chat_stream(
        &self,
        id: &str,
        user_msg: String,
        request_id: Option<String>,
        delivery: Option<wem_protocol::agent::run::DeliveryMode>,
        attachments: Vec<String>,
    ) -> Result<(), StartChatError> {
        let session = self
            .commands()
            .load(id)
            .await
            .ok_or(StartChatError::SessionNotFound)?;
        session
            .start_chat(user_msg, request_id, delivery, attachments)
            .await
    }

    pub async fn abort_session(&self, id: &str) -> Result<(), String> {
        // 活现场命令：没有装载就没有可中止的轮次，不透明装载
        if let Some(session) = self.commands().live(id) {
            return session.abort().await;
        }
        Err(format!("session {id} 不存在"))
    }

    /// 列出编辑快照点（session.snapshots RPC；惰性装载后读文件系统）
    pub async fn list_snapshots(
        &self,
        id: &str,
    ) -> Option<Vec<(String, crate::agent::snapshots::SnapshotManifest)>> {
        self.commands().load(id).await.map(|s| s.list_snapshots())
    }

    /// 列出统一回退点（session.rewind_points RPC）
    pub async fn list_rewind_points(
        &self,
        id: &str,
    ) -> Result<Vec<wem_protocol::agent::rewind::RewindPoint>, String> {
        let session = self
            .commands()
            .load(id)
            .await
            .ok_or_else(|| "会话不存在".to_string())?;
        // 回退点是历史投影，需要解析整份消息账本。放到阻塞线程执行，
        // 不让大会话的 JSON 解析占住 async worker、拖慢同连接后续命令。
        tokio::task::spawn_blocking(move || session.list_rewind_points())
            .await
            .map_err(|error| format!("读取回退点失败：{error}"))
    }

    /// 撤销到快照点（session.rewind RPC）
    pub async fn rewind_to_snapshot(&self, id: &str, point: &str) -> Result<usize, String> {
        let session = self
            .commands()
            .load(id)
            .await
            .ok_or_else(|| "会话不存在".to_string())?;
        session.rewind_to_snapshot(point).await
    }

    /// 回退对话，并可选地恢复同轮编辑快照（session.rewind_conversation RPC）
    pub async fn rewind_conversation(
        &self,
        id: &str,
        point_id: &str,
        reason: &str,
    ) -> Result<(), String> {
        let session = self
            .commands()
            .load(id)
            .await
            .ok_or_else(|| "会话不存在".to_string())?;
        session.rewind_conversation(point_id, reason).await
    }

    /// 终止长任务（session.task_terminate RPC）
    pub async fn terminate_task(&self, id: &str, task_id: &str) -> Result<bool, String> {
        let session = self
            .commands()
            .load(id)
            .await
            .ok_or_else(|| "会话不存在".to_string())?;
        session.terminate_task(task_id).await
    }

    /// 发给指定子 agent（session.send_to_sub_agent RPC）。TUI 观察某个子 agent 时
    /// 输入的目标——与模型的 send_to_sub_agent 工具同一条落地路径（Session::
    /// send_to_sub_agent），透明分流：运行中追加指令 / 空闲派活 / 休眠唤醒。
    /// agent_id 可传 id 或名字
    pub async fn send_to_sub_agent(
        &self,
        id: &str,
        agent_id: &str,
        message: &str,
    ) -> Result<(), String> {
        let session = self
            .commands()
            .load(id)
            .await
            .ok_or_else(|| "会话不存在".to_string())?;
        session.send_to_sub_agent(agent_id, message).await
    }

    /// 会话内历史检索（session.search RPC）
    pub async fn search_history(&self, id: &str, query: &str, limit: usize) -> Option<Vec<String>> {
        self.commands()
            .load(id)
            .await
            .map(|s| s.search_history(query, limit))
    }

    /// 列工作目录一层内容（session.list_files RPC）
    pub async fn list_files(
        &self,
        id: &str,
        subdir: Option<&str>,
    ) -> Result<Vec<crate::agent::sessions::types::DirEntryInfo>, String> {
        let session = self
            .commands()
            .load(id)
            .await
            .ok_or_else(|| "会话不存在".to_string())?;
        session.list_files(subdir).await
    }

    /// 读长任务输出（session.task_output RPC；offset = 增量起点）
    pub async fn read_task_output(
        &self,
        id: &str,
        task_id: &str,
        offset: Option<usize>,
    ) -> Result<TaskOutputResult, String> {
        let session = self
            .commands()
            .load(id)
            .await
            .ok_or_else(|| "会话不存在".to_string())?;
        session.read_task_output(task_id, offset).await
    }

    pub async fn resolve_permission(
        &self,
        id: &str,
        approval_id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), ResolvePermissionError> {
        let session = self
            .commands()
            .live(id)
            .ok_or(ResolvePermissionError::SessionNotFound)?;
        session.resolve_permission(approval_id, decision).await
    }

    /// 回答提问（ask_user；RPC session.resolve_question）。
    /// reply = 答案 + 结束原因（用户作答 / 超时自动继续 / 用户放弃）
    pub async fn resolve_question(
        &self,
        id: &str,
        reply: wem_protocol::agent::event::QuestionReply,
    ) -> Result<(), crate::agent::sessions::ResolveQuestionError> {
        let session = self
            .commands()
            .live(id)
            .ok_or(crate::agent::sessions::ResolveQuestionError::SessionNotFound)?;
        session.resolve_question(reply).await
    }

    pub async fn update_user_context(
        &self,
        id: &str,
        ctx: UserContext,
    ) -> Result<(), UpdateContextError> {
        let session = self
            .commands()
            .live(id)
            .ok_or(UpdateContextError::SessionNotFound)?;
        session.update_user_context(ctx).await
    }

    /// 构造 Session 订阅所需的完整初始快照。
    pub async fn session_snapshot(
        &self,
        id: &str,
    ) -> Result<wem_protocol::agent::session::SessionSnapshot, SnapshotError> {
        let session = self
            .commands()
            .load(id)
            .await
            .ok_or_else(|| SnapshotError::NotFound(format!("session {id}")))?;
        session.snapshot().await
    }

    pub async fn agent_snapshot(
        &self,
        id: &str,
        agent_id: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<wem_protocol::agent::snapshot::AgentSnapshot, SnapshotError> {
        let session = self
            .commands()
            .load(id)
            .await
            .ok_or_else(|| SnapshotError::NotFound(format!("session {id}")))?;
        session.agent_snapshot(agent_id, cursor, limit).await
    }

    pub async fn subscribe_agent_events(
        &self,
        id: &str,
        agent_id: &str,
    ) -> Option<broadcast::Receiver<wem_protocol::agent::event::AgentStreamEvent>> {
        let stream = self
            .commands()
            .load(id)
            .await?
            .agent_stream(agent_id)
            .await?;
        Some(stream.subscribe())
    }

    pub async fn subscribe_session_metadata(
        &self,
        id: &str,
    ) -> Option<broadcast::Receiver<String>> {
        Some(self.commands().load(id).await?.subscribe_metadata())
    }

    pub async fn agent_history(
        &self,
        id: &str,
        agent_id: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<wem_protocol::agent::snapshot::AgentHistoryPage, SnapshotError> {
        self.commands()
            .load(id)
            .await
            .ok_or_else(|| SnapshotError::NotFound(format!("session {id}")))?
            .agent_history(agent_id, cursor, limit)
            .await
    }

    /// 冷卸载：只移除内存里的 Session，消息历史、成员登记和任务事实保留在持久层。
    /// 有活跃 Run、排队输入、等待确认或运行中的后台任务时拒绝卸载。
    pub async fn unload_session(&self, id: &str) -> bool {
        let ticket = self.begin_session_gate(id);
        let _gate = ticket.lock().await;
        let Some(session) = self.get_session(id) else {
            return false;
        };
        let Some(closing) = session.try_close().await else {
            return false;
        };
        // 写锁只用来「排干在途读者」：拿到它即已达标，closing 标志本身
        // 会挡住后来者（work_lease 取锁后会二次检查该标志）。继续持锁去
        // await shutdown() 会让之后每个读者永久排不上队——通知循环正是
        // 这样被饿死，表现是任务完成不再有人被叫醒，而运行中的一轮照常
        drop(closing);
        session.execution.background.shutdown().await;
        let Some((_, removed_session)) = self
            .catalog
            .remove_if(id, |_, current| std::sync::Arc::ptr_eq(current, &session))
        else {
            session.reopen();
            return false;
        };
        removed_session.stop_task_notifications();
        drop(removed_session);
        true
    }

    pub async fn list_permissions(
        &self,
        id: &str,
    ) -> Result<wem_protocol::agent::permission::PermissionSnapshot, String> {
        let session = self
            .commands()
            .load(id)
            .await
            .ok_or_else(|| "会话不存在".to_string())?;
        Ok(session.list_permissions().await)
    }

    pub async fn force_compact(&self, id: &str) -> Result<(), String> {
        let session = self
            .commands()
            .load(id)
            .await
            .ok_or_else(|| "会话不存在".to_string())?;
        session.force_compact().await
    }

    /// 切换模型（agent_id 缺省 = 主 agent；子 agent 按 id 或名字寻址）。
    /// 语义见 Session::set_agent_model：下一轮生效，不打断运行中的一轮
    pub async fn set_session_model(
        &self,
        id: &str,
        agent_id: Option<&str>,
        model: String,
    ) -> Result<(), String> {
        let session = self
            .commands()
            .load(id)
            .await
            .ok_or_else(|| "会话不存在".to_string())?;
        session.set_agent_model(agent_id, model).await
    }

    /// 会话级思考档位（运行时覆盖；daemon 重启后回到 meta 快照值）
    pub async fn set_session_thinking(
        &self,
        id: &str,
        thinking: Option<String>,
    ) -> Result<(), String> {
        let session = self
            .commands()
            .load(id)
            .await
            .ok_or_else(|| "会话不存在".to_string())?;
        session.set_thinking(thinking).await?;
        Ok(())
    }

    /// 清空对话（session.clear RPC）：落清空边界 + 清内存上下文，二者一次做完
    pub async fn clear_conversation(&self, id: &str) -> Result<(), String> {
        let session = self
            .commands()
            .load(id)
            .await
            .ok_or_else(|| format!("session {id} 不存在"))?;
        session.clear_conversation().await?;
        Ok(())
    }

    /// 撤回排队输入（session.dequeue RPC；返回文本供客户端回填输入框）
    pub async fn dequeue_input(&self, id: &str, queued_id: &str) -> Result<String, String> {
        let session = self
            .commands()
            .load(id)
            .await
            .ok_or_else(|| "会话不存在".to_string())?;
        session.dequeue_input(queued_id).await
    }

    pub async fn cancel_sub_agent(&self, session_id: &str, agent_id: &str) -> Result<(), String> {
        let session = self
            .commands()
            .live(session_id)
            .ok_or_else(|| "会话不存在".to_string())?;
        session.cancel_sub_agent(agent_id).await
    }

    /// 取事件通道（便利转发，等价 get_session(id)?.event_sender()）
    pub fn get_event_sender(
        &self,
        id: &str,
    ) -> Option<crate::agent::event_stream::AgentEventStream> {
        self.get_session(id).map(|s| s.event_sender())
    }

    /// 补发某个成员的事件流里，seq 之后到现在的事件。纪元对不上或者隔得太久，
    /// 交回 None，调用方退回让客户端按快照重建
    pub async fn replay_agent_events(
        &self,
        id: &str,
        agent_id: &str,
        epoch: &str,
        seq: u64,
    ) -> Option<Vec<wem_protocol::agent::event::AgentStreamEvent>> {
        self.get_session(id)?
            .agent_stream(agent_id)
            .await?
            .replay_since(epoch, seq)
    }
}

/// 删除会话的数据目录（快照、上传、工具大结果都在这里）。
/// id 只允许是单一路径分量，根目录本身永不删除。
fn remove_session_data_dir(id: &str) {
    let sessions_root = wem_protocol::paths::sessions_root();
    let name = std::path::Path::new(id);
    if id == "." || id == ".." || name.components().count() != 1 {
        tracing::warn!("拒绝删除非法会话数据目录: {id}");
        return;
    }
    let dir = wem_protocol::paths::session_dir(id);
    if dir == sessions_root || !dir.starts_with(&sessions_root) {
        tracing::warn!("拒绝删除越界会话数据目录: {}", dir.display());
        return;
    }
    if let Err(e) = std::fs::remove_dir_all(&dir)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!("删除会话数据目录失败（{}）: {e}", dir.display());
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

    /// 全局助手创建分流：folder 归 NULL、锚点强制 ~/.wem/workspace（目录落盘）；
    /// 文件夹会话维持 folder 派生不变
    #[tokio::test]
    async fn global_session_branches_folder_and_anchor() {
        let mgr = SessionManager::new();

        // 助手：请求方 even 带了 working_dir 也被忽略（锚点由 daemon 统一决定）
        let req = wem_protocol::agent::session::CreateSessionRequest {
            global: Some(true),
            folder: Some("C:/somewhere/else".into()),
            ..Default::default()
        };
        let id = mgr.create_session(req.into()).expect("create session");

        let runtime = mgr.get_session(&id).unwrap().runtime();
        let rt = runtime.lock().await;
        assert!(rt.config.is_global);
        assert_eq!(
            rt.config.working_dir,
            wem_protocol::folder::assistant_working_dir()
        );
        drop(rt);
        // 锚点目录确实落盘
        assert!(wem_protocol::folder::assistant_working_dir().is_dir());

        // 对照：文件夹会话 working_dir 正常保留
        let proj = mgr
            .create_session(AgentConfig {
                working_dir: std::path::PathBuf::from("."),
                ..Default::default()
            })
            .expect("create folder session");
        let proj_rt = mgr.get_session(&proj).unwrap().runtime();
        let pr = proj_rt.lock().await;
        assert!(!pr.config.working_dir.as_os_str().is_empty());
    }

    #[tokio::test]
    async fn session_keeps_tool_policy_without_materializing_the_registry() {
        let mgr = SessionManager::new();
        let expected = vec!["read_file".to_string(), "not_installed_yet".to_string()];
        let id = mgr
            .create_session(AgentConfig {
                allowed_tools: expected.clone(),
                ..Default::default()
            })
            .expect("create session");

        let runtime = mgr.get_session(&id).unwrap().runtime();
        assert_eq!(runtime.lock().await.config.allowed_tools, expected);
    }

    #[test]
    fn agent_communication_tools_are_role_directional() {
        let mgr = SessionManager::new();
        let main = crate::agent::tools::AgentToolSet::resolve(
            &mgr.deps.tools,
            crate::agent::tools::ToolRole::Main,
            &[],
            &[],
            0,
        );
        assert!(main.contains("send_to_sub_agent"));
        assert!(!main.contains("send_to_main"));
        assert!(main.contains("release_agent"));
        for name in [
            "fork_current",
            "release_agent",
            "send_to_main",
            "send_to_sub_agent",
            "spawn_agent",
        ] {
            assert!(mgr.deps.tools.get(name).is_some(), "{name} 应注册");
            assert!(
                mgr.deps
                    .tools
                    .get(name)
                    .is_some_and(|entry| entry.source.is_none()),
                "{name} 应是运行时协议操作，不属于任何来源"
            );
        }
        assert!(
            !mgr.deps
                .tools
                .source_ids()
                .iter()
                .any(|source_id| source_id.as_str().starts_with("runtime:"))
        );

        let sub = crate::agent::tools::AgentToolSet::resolve(
            &mgr.deps.tools,
            crate::agent::tools::ToolRole::SubAgent,
            &[],
            &[],
            0,
        );
        assert!(sub.contains("send_to_main"));
        assert!(!sub.contains("send_to_sub_agent"));
        assert!(!sub.contains("release_agent"));
    }

    /// 子 agent 继承的是一份**改名前的旧白名单**（会话配置持久化了当时的
    /// 工具集快照，里面写的是 file_read 一类旧名）：求交前必须归一到规范名，
    /// 否则旧名被字面剔除，子 agent 丢掉读文件工具——实测八个子 agent 里
    /// 五个报「没有 read_file」的根因就在这里。回传通道不受白名单裁剪，
    /// 在真实装配下同样要在。
    #[test]
    fn sub_agent_with_stale_allowlist_keeps_core_tools() {
        let mgr = SessionManager::new();
        let stale = vec!["file_read".to_string(), "file_write".to_string()];
        let set = crate::agent::tools::AgentToolSet::resolve(
            &mgr.deps.tools,
            crate::agent::tools::ToolRole::SubAgent,
            &stale,
            &[],
            0,
        );
        assert!(
            set.contains("read_file"),
            "旧名 file_read 应归一为 read_file"
        );
        assert!(
            set.contains("write_file"),
            "旧名 file_write 应归一为 write_file"
        );
        assert!(set.contains("send_to_main"), "回传通道始终在");
    }

    #[tokio::test]
    async fn source_set_enabled_updates_the_next_tool_surface() {
        let mgr = SessionManager::new();
        let id = mgr.create_session(AgentConfig::default()).unwrap();
        let session = mgr.get_session(&id).unwrap();

        session
            .set_source_enabled("main", "builtin:web", true)
            .await
            .unwrap();
        let snapshot = session.context_snapshot("main").await.unwrap();
        let tool_names = snapshot
            .entries
            .iter()
            .filter_map(|entry| match entry {
                wem_protocol::agent::context::ContextEntry::ToolSet(tool_set) => Some(
                    tool_set
                        .tools
                        .iter()
                        .map(|tool| tool.name.as_str())
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            })
            .flatten()
            .collect::<Vec<_>>();
        assert!(tool_names.contains(&"web_fetch"));

        session
            .set_source_enabled("main", "builtin:web", false)
            .await
            .unwrap();
        let runtime = mgr.get_session(&id).unwrap().runtime();
        assert!(
            !runtime
                .lock()
                .await
                .config
                .enabled_sources
                .contains(&"builtin:web".to_string())
        );
    }

    #[tokio::test]
    async fn source_set_enabled_rejects_core_and_schema_overflow() {
        let mgr = SessionManager::new();
        let policy = wem_protocol::agent::context::ContextPolicy {
            tool_schema_budget: 1,
            ..Default::default()
        };
        let id = mgr
            .create_session(AgentConfig {
                context_policy: Some(policy),
                ..Default::default()
            })
            .unwrap();
        let session = mgr.get_session(&id).unwrap();

        let core = session
            .set_source_enabled("main", "builtin:filesystem", false)
            .await
            .unwrap_err();
        assert!(core.contains("核心能力"));

        let overflow = session
            .set_source_enabled("main", "builtin:web", true)
            .await
            .unwrap_err();
        assert!(overflow.contains("schema 预算"));
    }

    /// 排队投递：忙时 start_chat 入队（不拒绝）；abort **一条都不清**（打断
    /// 只是让这一轮别跑了，排的话下一轮照发）；终止判定把两档一次取尽且保序
    #[tokio::test]
    async fn busy_send_queues_and_abort_keeps_all_for_next_turn() {
        use crate::agent::runtime::DeliveryTiming;
        use wem_protocol::agent::event::AgentRunState;
        use wem_protocol::agent::run::DeliveryMode;

        let mgr = SessionManager::new();
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        let runtime = mgr.get_session(&id).unwrap().runtime();
        let session = mgr.get_session(&id).unwrap();

        // 置忙（模拟进行中的轮次）
        runtime.lock().await.set_state(AgentRunState::Running);

        // 混排：先「等本轮结束」，再「并入当前轮」，最后再一条「等本轮结束」
        session
            .start_chat("later task".into(), None, None, Vec::new())
            .await
            .unwrap();
        session
            .start_chat(
                "stop touching tests".into(),
                None,
                Some(DeliveryMode::Steer),
                Vec::new(),
            )
            .await
            .unwrap();
        session
            .start_chat("also later".into(), None, None, Vec::new())
            .await
            .unwrap();
        {
            let rt = runtime.lock().await;
            assert_eq!(rt.pending.len(), 3, "三条都进同一条待投递队列");
            assert_eq!(
                rt.pending[0].timing,
                DeliveryTiming::NextTurn,
                "缺省是等本轮结束"
            );
            assert_eq!(
                rt.pending[1].timing,
                DeliveryTiming::NextStep,
                "steer 是并入当前轮"
            );
            assert_eq!(rt.pending[2].timing, DeliveryTiming::NextTurn);
        }

        // abort：队列原样保留——排着的消息由下一轮按序发出去
        session.abort().await.unwrap();
        {
            let mut rt = runtime.lock().await;
            assert_eq!(
                rt.pending.len(),
                3,
                "打断不清队列（此前把 steer 一档作废，实拍「一打断就丢话」）"
            );
            // 下一轮起轮时整队提档，按序投递
            let drained = rt.drain_pending();
            assert_eq!(drained.len(), 3);
            assert_eq!(drained[0].message.text_content(), Some("later task"));
            assert_eq!(
                drained[1].message.text_content(),
                Some("stop touching tests"),
                "被打断时排着的那句仍在队里、位置不变"
            );
            assert_eq!(drained[2].message.text_content(), Some("also later"));
            assert!(rt.drain_pending().is_empty(), "再取为空");
        }

        // 兜底：steer 没赶上 step 边界（收尾窗口）时，终止判定也要一起
        // 取走，不滞留到下次发送
        runtime.lock().await.set_state(AgentRunState::Running);
        session
            .start_chat(
                "steer me".into(),
                None,
                Some(DeliveryMode::Steer),
                Vec::new(),
            )
            .await
            .unwrap();
        session
            .start_chat("follow me".into(), None, None, Vec::new())
            .await
            .unwrap();
        let drained = runtime.lock().await.drain_pending();
        assert_eq!(drained.len(), 2, "两档混排一次取尽且保序");
        assert_eq!(drained[0].message.text_content(), Some("steer me"));
        assert_eq!(drained[1].message.text_content(), Some("follow me"));
    }

    #[tokio::test]
    async fn agent_events_are_isolated_by_explicit_subscription() {
        let mgr = SessionManager::new();
        let a = mgr
            .create_session(AgentConfig::default())
            .expect("create session a");
        let b = mgr
            .create_session(AgentConfig::default())
            .expect("create session b");
        let mut events_a = mgr.get_event_sender(&a).unwrap().subscribe();
        let mut events_b = mgr.get_event_sender(&b).unwrap().subscribe();

        mgr.get_session(&a).unwrap().event_sender().send(
            wem_protocol::agent::event::AgentEvent::RunSettled {
                outcome: wem_protocol::agent::run::RunOutcome::Completed,
            },
        );
        mgr.get_session(&b)
            .unwrap()
            .event_sender()
            .send(wem_protocol::agent::event::AgentEvent::TextDelta { text: "x".into() });

        let event_a = events_a.recv().await.unwrap();
        let event_b = events_b.recv().await.unwrap();
        assert_eq!(event_a.session_id, a);
        assert_eq!(event_b.session_id, b);
        assert_eq!(event_a.agent_id, "main");
        assert_eq!(event_b.agent_id, "main");
    }

    /// 房间模型不变量：会话建好即含主 agent；销毁后表移除
    #[tokio::test]
    async fn room_always_contains_main() {
        let mgr = SessionManager::new();
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        let session = mgr.get_session(&id).unwrap();
        assert_eq!(session.sub_count(), 0);
        assert!(session.main_agent.runtime.is_some());
        drop(session);
        assert!(mgr.destroy_session(&id).await);
    }

    #[tokio::test]
    async fn task_notice_is_consumed_only_by_owning_session() {
        let mgr = SessionManager::new();
        let first = mgr
            .create_session(AgentConfig::default())
            .expect("create first session");
        let second = mgr
            .create_session(AgentConfig::default())
            .expect("create second session");
        let mut first_events = mgr
            .get_event_sender(&first)
            .expect("first event channel")
            .subscribe();
        let mut second_events = mgr
            .get_event_sender(&second)
            .expect("second event channel")
            .subscribe();

        mgr.get_session(&first)
            .unwrap()
            .execution
            .tasks
            // 系统提示来源：验证通知只被所属会话消费。到达信号是 InputQueued
            //（注入队列即发出）——SystemNotice 只留给不进队列的纯广播
            .notify(crate::agent::tasks::Notice::system(
                None,
                "first finished".into(),
            ));

        let mut saw_notice = false;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline {
            let Ok(event) = tokio::time::timeout_at(deadline, first_events.recv()).await else {
                break;
            };
            let event = event.expect("event channel open");
            if matches!(
                &event.event,
                wem_protocol::agent::event::AgentEvent::InputQueued { text, .. }
                    if text.contains("first finished")
            ) {
                saw_notice = true;
                break;
            }
        }
        assert!(saw_notice, "注入通知应以 InputQueued 到达所属会话");
        assert!(
            second_events.try_recv().is_err(),
            "notice leaked into another session"
        );
    }

    /// daemon 退休前的交代：仍在跑的后台任务要留下「被中断」的历史说明。
    /// 否则下一轮模型只看到 interrupted 状态位，不知道任务为什么没有结果
    #[tokio::test]
    async fn retirement_notes_interrupted_tasks() {
        let mgr = SessionManager::new();
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        let session = mgr.get_session(&id).unwrap();
        let _guard = session
            .execution
            .tasks
            .clone()
            .spawn(crate::agent::tasks::TaskSpawn {
                agent_id: "main".into(),
                kind: crate::agent::tasks::TaskKind::background_command(),
                summary: "cargo test".into(),
                output: None,
                stop: None,
            });

        assert_eq!(
            mgr.note_interrupted_tasks(),
            1,
            "一个进行中任务应写一条说明"
        );
    }

    /// 机器事件（任务完成 / 定时唤醒）进上下文但不进对话流——通知循环
    /// 不广播 SystemNotice，人类不想在对话里读到这类噪音
    #[tokio::test]
    async fn machine_notices_stay_out_of_chat_events() {
        let mgr = SessionManager::new();
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        let mut events = mgr
            .get_event_sender(&id)
            .expect("session event channel")
            .subscribe();

        mgr.get_session(&id)
            .unwrap()
            .execution
            .tasks
            .notify(crate::agent::tasks::Notice::task(
                "main",
                "t1",
                "build ok".into(),
            ));

        // 注入会起轮，状态机也会产生事件；只断言「没有对话流通知」——
        // 任务完成不该以 SystemNotice 的形式出现在对话区
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(300);
        while let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) {
            match tokio::time::timeout(remaining, events.recv()).await {
                Ok(Ok(event)) => assert!(
                    !matches!(
                        event.event,
                        wem_protocol::agent::event::AgentEvent::SystemNotice { ref text }
                            if text.contains("build ok")
                    ),
                    "任务完成通知不应广播到对话流"
                ),
                _ => break,
            }
        }
    }

    #[tokio::test]
    async fn destroy_removes_session_data_dir() {
        let mgr = SessionManager::new();
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        let dir = wem_protocol::paths::session_dir(&id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("probe"), b"x").unwrap();

        assert!(mgr.destroy_session(&id).await);
        assert!(!dir.exists(), "会话销毁后数据目录应被删除");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 会话快照带运行时配置：快照读的是「会话当前在用的模型」（set_model 改的
    /// 就是这个字段），客户端据此恢复——而不必依赖全局默认
    #[tokio::test]
    async fn session_snapshot_carries_current_model() {
        let mgr = SessionManager::new();
        let id = mgr
            .create_session(AgentConfig {
                model: "m-a".into(),
                ..Default::default()
            })
            .expect("create session");
        let snap = mgr.session_snapshot(&id).await.expect("会话应可快照");
        assert_eq!(snap.main_agent.config.model, "m-a");
        // 运行期改配置（等价 set_model 的效果）→ 快照跟着变
        mgr.get_session(&id)
            .unwrap()
            .runtime()
            .lock()
            .await
            .config
            .model = "m-b".into();
        let snap = mgr.session_snapshot(&id).await.unwrap();
        assert_eq!(snap.main_agent.config.model, "m-b");
    }

    #[tokio::test]
    async fn agent_snapshot_lifecycle_is_derived_from_runtime() {
        let mgr = SessionManager::new();
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        mgr.get_session(&id)
            .unwrap()
            .runtime()
            .lock()
            .await
            .set_state(wem_protocol::agent::event::AgentRunState::Running);

        let snapshot = mgr
            .agent_snapshot(&id, "main", None, 10)
            .await
            .expect("main snapshot");
        assert_eq!(
            snapshot.run_state,
            Some(wem_protocol::agent::event::AgentRunState::Running)
        );
    }

    #[tokio::test]
    async fn session_snapshot_carries_roster_and_queue() {
        let mgr = SessionManager::new();
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        let runtime = mgr.get_session(&id).unwrap().runtime();
        runtime.lock().await.enqueue(
            crate::agent::runtime::DeliveryTiming::NextTurn,
            "q1".into(),
            wem_protocol::agent::message::Message::user("queued"),
            wem_protocol::agent::run::InboundSource::User,
        );

        let view = mgr.session_snapshot(&id).await.expect("会话应有读模型");
        assert_eq!(view.session_id, id);
        assert_eq!(view.roster.main_agent.id, "main");
        assert_eq!(view.queued_inputs.len(), 1);
        assert_eq!(view.queued_inputs[0].text, "queued");
    }

    #[tokio::test]
    async fn agent_snapshot_recovers_history_and_terminal_fact() {
        let mgr = SessionManager::with_db(
            crate::repo::init_memory_db(),
            SessionManagerConfig::default(),
            crate::agent::provider::ModelRegistry::empty(),
            crate::agent::tools::ToolRegistry::new(),
            crate::agent::hooks::HookEngine::new(Vec::new()),
        );
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        let session = mgr.get_session(&id).unwrap();
        let log = session.agent_message_log();
        log.append(&wem_protocol::agent::message::Message::user("hello"))
            .unwrap();
        log.write(&crate::agent::ledger::HistoryWrite::RunEnded {
            run: wem_protocol::agent::run::RunEnded {
                outcome: wem_protocol::agent::run::RunOutcome::Failed,
                error: Some("boom".into()),
                at: "2026-11-12T00:00:00Z".into(),
            },
        })
        .unwrap();

        let snapshot = mgr
            .agent_snapshot(&id, "main", None, 20)
            .await
            .expect("main snapshot");
        assert_eq!(snapshot.history.entries.len(), 2);
        assert_eq!(
            snapshot.last_run.unwrap().outcome,
            wem_protocol::agent::run::RunOutcome::Failed
        );
    }

    #[tokio::test]
    async fn unload_session_requires_idle() {
        use wem_protocol::agent::event::AgentRunState;

        let mgr = SessionManager::new();
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        let runtime = mgr.get_session(&id).unwrap().runtime();
        runtime.lock().await.set_state(AgentRunState::Running);
        assert!(!mgr.unload_session(&id).await);

        runtime.lock().await.set_state(AgentRunState::Idle);
        assert!(mgr.unload_session(&id).await);
        assert!(mgr.get_session(&id).is_none());
    }

    #[tokio::test]
    async fn rewind_point_binds_snapshot_and_restores_conversation()
    -> Result<(), Box<dyn std::error::Error>> {
        let mgr = SessionManager::with_db(
            crate::repo::init_memory_db(),
            SessionManagerConfig::default(),
            crate::agent::provider::ModelRegistry::empty(),
            crate::agent::tools::ToolRegistry::new(),
            crate::agent::hooks::HookEngine::new(Vec::new()),
        );
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        let session = mgr.get_session(&id).unwrap();
        let history = session.agent_message_log();

        history.append(&wem_protocol::agent::message::Message::user("帮我改文件"))?;
        history.append(&wem_protocol::agent::message::Message::assistant(
            "已经改完",
        ))?;

        let dir = std::env::temp_dir().join(format!("wem_rewind_bind_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.txt");
        std::fs::write(&file, "original").unwrap();

        let store = crate::agent::snapshots::SnapshotStore::new(&id);
        let point = store.open_point().unwrap();
        store.save_file(&point, &file);
        std::fs::write(&file, "changed").unwrap();

        let points = session.list_rewind_points();
        let target = points
            .iter()
            .find(|point| point.snapshot_point.is_some())
            .expect("快照应绑定到用户消息边界");
        assert_eq!(target.files, vec![file.to_string_lossy().to_string()]);

        session
            .rewind_conversation(&target.id, "test rewind")
            .await
            .unwrap();

        assert_eq!(std::fs::read_to_string(&file).unwrap(), "original");
        let effective = history.effective_messages()?;
        let texts: Vec<&str> = effective.iter().filter_map(|m| m.text_content()).collect();
        assert!(
            texts.iter().any(|text| text.contains("帮我改文件")),
            "目标边界前的用户消息应保留"
        );
        assert!(
            !texts.iter().any(|text| text.contains("已经改完")),
            "目标边界后的助手消息应被遮蔽"
        );

        // 第一次恢复前保存的是 changed；再次选择同一边界应把这份“回退前状态”
        // 拿回来，用户可以反向撤销。
        session
            .rewind_conversation(&target.id, "undo rewind")
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "changed");

        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(wem_protocol::paths::session_dir(&id)).ok();
        Ok(())
    }

    #[tokio::test]
    async fn rewind_rejects_running_conversation() {
        let mgr = SessionManager::new();
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        let runtime = mgr.get_session(&id).unwrap().runtime();
        runtime
            .lock()
            .await
            .set_state(wem_protocol::agent::event::AgentRunState::Running);

        let session = mgr.get_session(&id).unwrap();
        let err = session
            .rewind_conversation("seq-0", "too busy")
            .await
            .expect_err("运行中不允许回退");
        assert!(err.contains("正在运行"), "错误应说明会话仍在运行：{err}");
    }

    #[tokio::test]
    async fn unload_then_load_restores_persisted_session() {
        let mgr = SessionManager::with_db(
            crate::repo::init_memory_db(),
            SessionManagerConfig::default(),
            crate::agent::provider::ModelRegistry::empty(),
            crate::agent::tools::ToolRegistry::new(),
            crate::agent::hooks::HookEngine::new(Vec::new()),
        );
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");

        assert!(mgr.unload_session(&id).await);
        assert!(mgr.load_session(&id).await);
        assert!(mgr.session_snapshot(&id).await.is_ok());
    }

    #[tokio::test]
    async fn config_update_changes_agent_state_without_writing_dialogue_log() {
        let db = crate::repo::init_memory_db();
        let mgr = SessionManager::with_db(
            db.clone(),
            SessionManagerConfig::default(),
            crate::agent::provider::ModelRegistry::empty(),
            crate::agent::tools::ToolRegistry::new(),
            crate::agent::hooks::HookEngine::new(Vec::new()),
        );
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        mgr.set_session_thinking(&id, Some("high".into()))
            .await
            .unwrap();

        let session = mgr.get_session(&id).unwrap();
        assert!(
            session
                .agent_message_log()
                .effective_messages()
                .unwrap()
                .is_empty()
        );
        let config = crate::repo::agent_repo::get_config(&db, &main_agent_key(&id)).unwrap();
        assert_eq!(config.thinking.as_deref(), Some("high"));
    }
}
