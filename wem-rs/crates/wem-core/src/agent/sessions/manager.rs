//! SessionManager — 会话表 + 装配点 + 全局资源与全局操作
//!
//! 本文件是 SessionManager 概念的全部，按分栏组织：
//! - 会话表与生命周期：create / load（惰性装载）/ get / destroy / list
//! - 装配：构造 ExecContext（外部资源一次性注入 Session，热重载经共享句柄生效）
//! - 全局操作：reload_config / list_models / stats / agent_log（纯 DB 查询）
//! - 对外服务窗口：RPC / 直连的会话级入口（load + get + 转发的一行壳）
//!
//! 会话自己的事 Session 答（session.rs）；监听循环在 watchers.rs（独立函数）、
//! 工具回调路由在 control.rs。设计要点：
//! - 创建写入 agents 当前状态；列表索引行等首条用户消息才物化
//! - 冷启动：daemon 重启后不预装载任何会话；load_session 按需从事件日志派生
//! - 崩溃中断：轮次边界不写日志，按消息序列尾部推断

use std::sync::Arc;

use dashmap::DashMap;
use tokio::sync::{Mutex, broadcast};

use wem_protocol::config::Config;
use wem_protocol::event::AgentEvent;
use wem_protocol::permission::ApprovalDecision;
use wem_protocol::session::{AgentConfig, SessionRoster, SessionSummary, UserContext};

use super::control::SessionControl;
use super::events::HistoryEvent;
use super::exec_context::ExecContext;
use super::session::Session;
use super::types::{ReloadSummary, ResolvePermissionError, StartChatError, UpdateContextError};
use crate::agent::runtime::AgentRuntime;

pub struct SessionManager {
    /// 全部活跃会话（与 SessionControl / watchers 共享句柄）
    sessions: Arc<DashMap<String, Arc<Session>>>,
    /// 执行上下文：装配源（create/load 注入 Session）+ 全局操作的数据面
    exec: ExecContext,
}

impl SessionManager {
    /// 无 DB 构造（测试/内存）：空配置
    pub fn new() -> Self {
        Self::assemble(
            None,
            wem_protocol::context::ContextPolicy::default(),
            crate::agent::provider::ModelRegistry::empty(),
            crate::agent::tools::ToolRegistry::new(),
            crate::agent::hooks::HookEngine::new(Vec::new()),
            10,
            300,
        )
    }

    /// 带 DB + 配置构造（daemon）：启动时修复未闭合 loop，不做预装载（冷启动）。
    /// global_policy 来自 wem.json [agent].context_policy；registry/tools/hooks
    /// 是起执行的全局资源，一并归装配源
    pub fn with_db(
        db: crate::repo::Db,
        global_policy: wem_protocol::context::ContextPolicy,
        registry: crate::agent::provider::ModelRegistry,
        tools: crate::agent::tools::ToolRegistry,
        hooks: crate::agent::hooks::HookEngine,
        max_sub_agents: usize,
        idle_timeout_secs: u64,
    ) -> Self {
        Self::assemble(
            Some(db),
            global_policy,
            registry,
            tools,
            hooks,
            max_sub_agents,
            idle_timeout_secs,
        )
    }

    fn assemble(
        db: Option<crate::repo::Db>,
        global_policy: wem_protocol::context::ContextPolicy,
        registry: crate::agent::provider::ModelRegistry,
        mut tools: crate::agent::tools::ToolRegistry,
        hooks: crate::agent::hooks::HookEngine,
        max_sub_agents: usize,
        idle_timeout_secs: u64,
    ) -> Self {
        let (all_events_tx, _) = broadcast::channel(1024);
        let sessions = Arc::new(DashMap::new());
        // 会话域的 agent 工具在装配期注册：构造时捕获控制回调，
        // 不经 ToolContext——工具系统对子 agent 的知识为零。
        // 注册必须发生在 registry 被 Arc 共享之前
        let control: Arc<dyn super::agent_tools::AgentControl> =
            Arc::new(SessionControl(sessions.clone()));
        super::agent_tools::register_agent_tools(&mut tools, control.clone());
        let exec = ExecContext {
            db,
            registry: Arc::new(std::sync::RwLock::new(registry)),
            tools: Arc::new(tools),
            hooks: Arc::new(std::sync::RwLock::new(hooks)),
            stats: Arc::new(crate::agent::stats::AgentStats::new()),
            global_policy,
            max_sub_agents: Arc::new(std::sync::RwLock::new(max_sub_agents)),
            idle_timeout_secs: Arc::new(std::sync::RwLock::new(idle_timeout_secs)),
            all_events_tx,
            control,
        };
        Self { sessions, exec }
    }

    // ─── 会话表句柄（watchers / control 并发访问用）──────────

    /// 会话表共享句柄
    pub fn sessions_map(&self) -> Arc<DashMap<String, Arc<Session>>> {
        self.sessions.clone()
    }

    /// 执行上下文拷贝（装配资源 + 全局配置的共享句柄）
    pub fn exec_ctx(&self) -> ExecContext {
        self.exec.clone()
    }

    // ─── 全局事件通道 ────────────────────────────────────────

    /// 订阅全部会话的实时事件（daemon 每连接转发任务用；元素 = session_id + agent_id + 事件）
    pub fn subscribe_all_events(
        &self,
    ) -> broadcast::Receiver<(String, Option<String>, AgentEvent)> {
        self.exec.all_events_tx.subscribe()
    }

    /// 订阅执行单元名册变化（session_id 粒度；daemon 收到后重算 roster
    /// 推给客户端——执行单元条的数据源）
    pub fn subscribe_roster_changes(&self) -> broadcast::Receiver<String> {
        self.exec.tools.task_registry().subscribe_changes()
    }

    // ─── 会话表与生命周期 ────────────────────────────────────

    /// 新建会话：分配 id，并在 agents 表写 main 当前状态与配置；
    /// 列表索引行等首条用户消息才物化。
    /// 默认成员：user + 一个主 agent（带能力配置，随事件日志持久化）
    pub fn create_session(&self, config: AgentConfig) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        // 全局助手：归属 NULL（不进项目列表），锚点强制 ~/.wem/workspace
        //（首次创建即落盘；请求方传的 working_dir 对助手无意义，忽略）
        let mut config = config;
        // allowed_tools 保留为筛选策略；每个 Step 再与工具箱解析成 AgentToolSet。
        if config.is_global {
            let ws = wem_protocol::project::assistant_workspace();
            let _ = std::fs::create_dir_all(&ws);
            config.working_dir = ws;
        }
        let main_agent_id = format!("main-{id}");
        if let Some(db) = self.exec.db.as_ref() {
            crate::repo::agent_repo::insert_main(db, &main_agent_id, &id, &config)
                .expect("persist main agent config");
        }
        self.assemble_session(id.clone(), config, Vec::new());
        id
    }

    /// 装配会话（create/load 共用）：配置规整后的 AgentConfig + 重放产物 →
    /// 建 runtime（注入 ExecContext 资源）+ 起事件转发 + 入表
    fn assemble_session(
        &self,
        id: String,
        config: AgentConfig,
        viewed: Vec<wem_protocol::message::Message>,
    ) {
        let workspace = Session::derive_workspace(&config);
        let session_cancel = tokio_util::sync::CancellationToken::new();
        let main_agent_id = format!("main-{id}");
        // event_tx 先建（runtime 的执行依赖要持有）
        let (event_tx, _) = broadcast::channel(256);
        let deps = self.exec.runtime_deps(
            event_tx.clone(),
            self.exec.main_persist_fn(main_agent_id.clone(), id.clone()),
        );
        let main_runtime = Arc::new(Mutex::new(AgentRuntime::new(
            config.clone(),
            &self.exec.global_policy,
            viewed,
            session_cancel.clone(),
            deps,
        )));
        self.exec.forward_events(&id, None, &event_tx);
        self.sessions.insert(
            id.clone(),
            Arc::new(Session::new(
                id,
                workspace,
                session_cancel,
                main_runtime,
                event_tx,
                self.exec.clone(),
            )),
        );
    }

    /// 惰性装载：DB 有此会话且不在内存 → 重放事件日志恢复 → 驻留。
    /// 已活跃直接成功；DB 无此会话返回 false。消息投影在主 agent 的
    /// ContextManager 里，要内容走 Session::messages / session_messages
    pub fn load_session(&self, id: &str) -> bool {
        if self.sessions.contains_key(id) {
            return true;
        }
        let Some(db) = self.exec.db.as_ref() else {
            return false;
        };
        let conn = crate::repo::init::lock_db(db);
        // 索引行存在（正常）或有事件日志（孤儿：创建后从未发消息、索引行缺）都
        // 装载；孤儿顺带补物化——重启后的 /resume 从此够得到它
        let indexed = crate::repo::session_repo::exists(&conn, id).unwrap_or(false);
        let main_agent_id = format!("main-{id}");
        let has_config = crate::repo::agent_repo::exists_conn(&conn, &main_agent_id);
        let orphan = !indexed
            && (has_config || crate::repo::session_repo::has_events(&conn, &main_agent_id));
        if !indexed && !orphan {
            return false;
        }
        if orphan {
            let _ = crate::repo::session_repo::materialize(
                &conn,
                &main_agent_id,
                id,
                &crate::util::now_iso(),
            );
        }
        drop(conn);
        // 恢复 = 从表实例化：当前配置表恢复配置；日志派生失败时拒绝装载，
        // 不把坏流伪装成空会话
        let history = self.exec.main_agent_event_log(&main_agent_id, id);
        let snapshot_store = crate::agent::sessions::SnapshotStore::new(id);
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
        let mut viewed = match history.derive_messages() {
            Ok(viewed) => viewed,
            Err(error) => {
                tracing::error!(session = %id, %error, "装载会话：对话日志损坏");
                return false;
            }
        };
        // 崩溃恢复重投：旧日志先派生成功，再把未消费的排队条目转正为普通
        // 用户消息并合入内存视图（从未被处理过，重投安全）
        let pending = match history.pending_queued_inputs() {
            Ok(pending) => pending,
            Err(error) => {
                tracing::warn!(session = %id, %error, "装载会话：读取排队输入失败");
                return false;
            }
        };
        if !pending.is_empty() {
            let persist = self
                .exec
                .main_persist_fn(main_agent_id.clone(), id.to_string());
            let ids: Vec<String> = pending.iter().map(|(qid, _)| qid.clone()).collect();
            for (_, message) in &pending {
                if let Err(error) = persist(HistoryEvent::message(message.clone())) {
                    tracing::warn!(session = %id, %error, "装载会话：重投排队输入失败");
                    return false;
                }
            }
            if let Err(error) = persist(HistoryEvent::InputClaimed { ids }) {
                tracing::warn!(session = %id, %error, "装载会话：销账排队输入失败");
                return false;
            }
            viewed.extend(pending.into_iter().map(|(_, message)| message));
        }
        let config = self
            .exec
            .db
            .as_ref()
            .and_then(|db| crate::repo::agent_repo::get_config(db, &main_agent_id))
            .unwrap_or_default();
        self.assemble_session(id.to_string(), config, viewed);
        if let Some(db) = self.exec.db.as_ref() {
            self.exec
                .tools
                .background_manager()
                .restore_history(id, &crate::repo::background_repo::list_by_session(db, id));
        }
        // 恢复子 agent 登记：DB 里该会话的登记行以休眠态入成员表（不建
        // runtime——唤醒时从执行流重放重建）。不做这步的话重启后模型
        // 看不到自己名下的子 agent，cancel / release / 派活全部失败
        if let Some(db) = self.exec.db.as_ref() {
            let session = self.sessions.get(id).map(|e| e.value().clone());
            if let Some(session) = session {
                let agents_map = session.sub_agents_map();
                for row in crate::repo::agent_repo::list_by_session(db, id) {
                    if row.kind != "sub" || row.status == "released" {
                        continue;
                    }
                    if agents_map.contains_key(&row.id) {
                        continue;
                    }
                    // 登记表是内存态（重启即失）：恢复成员表时一并补登记
                    //（Idle 在册）——否则重启后 task_list / task_output 看不到
                    // 这些还活着的休眠子 agent，模型面与界面两个真相源裂开
                    {
                        let registry = self.exec.tools.task_registry();
                        registry.clone().spawn_with_id(
                            id,
                            &row.id,
                            session.sub_task_spawn(&row.id, &row.summary, &row.name),
                        );
                        registry.settle(id, &row.id, crate::agent::tasks::TaskStatus::Idle);
                    }
                    agents_map.insert(
                        row.id.clone(),
                        crate::agent::sessions::session::AgentEntry {
                            runtime: None,
                            name: row.name,
                            summary: row.summary,
                            status: wem_protocol::event::AgentLifecycle::Hibernated,
                            last_active: std::time::Instant::now(),
                        },
                    );
                }
            }
        }
        tracing::info!("会话 {id} 惰性装载完成");
        true
    }

    /// 取会话对象（Arc 共享；调用方跨 await 持有安全）
    pub fn get_session(&self, id: &str) -> Option<Arc<Session>> {
        self.sessions.get(id).map(|e| e.value().clone())
    }

    /// 取主 agent 运行时（便利转发，等价 get_session(id)?.runtime()）
    pub fn get_runtime(&self, id: &str) -> Option<Arc<Mutex<AgentRuntime>>> {
        self.sessions.get(id).map(|e| e.runtime())
    }

    /// 销毁会话：先取消全体成员的执行与后台维护任务，再卸载内存 + 删 DB。
    /// 子 agent 的对话记录（agent_event_logs 里键 = agent_id 的行）一并删——
    /// 它们只被成员表引用，会话亡了就是无主数据
    pub fn destroy_session(&self, id: &str) -> bool {
        let main_agent_id = format!("main-{id}");
        let mut agent_ids = vec![main_agent_id.clone()];
        if let Some(entry) = self.sessions.get(id) {
            // 会话级令牌：一次取消全体 agent（主 + 子）的后台维护任务——
            // 子 agent 各持同一令牌的 clone，不用逐个找
            entry.session_cancel.cancel();
            // 各成员「这一轮」的取消令牌逐个取消（直接读成员表，不经过主 agent）。
            // 不取消的话子执行会继续跑完烧 token，且落定时会话已亡
            let main_rt = entry.runtime();
            if let Ok(guard) = main_rt.try_lock() {
                guard.cancel.cancel();
            }
            for agent in entry.sub_agents_map().iter() {
                if let Some(rt) = agent.value().runtime.as_ref()
                    && let Ok(guard) = rt.try_lock()
                {
                    guard.cancel.cancel();
                }
                agent_ids.push(agent.key().clone());
            }
        }
        // 会话名下的持久进程随会话终止（ExecManager 是全局表，不终止就成
        // 孤儿——shell_exec 的说明承诺「会话结束进程死」，在这里兑现）；
        // 任务登记行一并清（daemon 长跑不积死行）
        if let Some(db) = self.exec.db.as_ref() {
            agent_ids.extend(
                crate::repo::agent_repo::list_by_session(db, id)
                    .into_iter()
                    .map(|row| row.id),
            );
        }
        agent_ids.sort();
        agent_ids.dedup();

        let task_registry = self.exec.tools.task_registry();
        let exec_mgr = self.exec.tools.exec_manager();
        for record in task_registry.list(id) {
            if record.kind.is_process()
                && let Ok(pid) = record.id.parse::<u64>()
            {
                exec_mgr.remove(id, pid);
            }
        }
        task_registry.remove_session(id);
        self.exec.tools.file_tracker().clear_session(id);
        let removed = self.sessions.remove(id).is_some();
        if removed {
            if let Some(db) = self.exec.db.as_ref() {
                // 主日志、活跃子日志和已释放子日志一并删除。
                for agent_id in &agent_ids {
                    let _ = self.exec.agent_event_log(agent_id).delete();
                }
                crate::repo::agent_repo::delete_by_session(db, id);
                crate::repo::background_repo::delete_by_session(db, id);
                let conn = crate::repo::init::lock_db(db);
                for agent_id in &agent_ids {
                    let _ = crate::repo::session_repo::delete_agent_inputs(&conn, agent_id);
                }
                let _ = crate::repo::session_repo::delete_session(&conn, id);
            }
            remove_session_data_dir(id);
        }
        removed
    }

    // ─── 信息查询（DB 索引行）────────────────────────────────

    /// 会话摘要列表（DB 索引行；workspace 过滤：None=全部）
    pub fn list_session_summaries(&self, workspace: Option<&str>) -> Vec<SessionSummary> {
        let Some(db) = self.exec.db.as_ref() else {
            return Vec::new();
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::list_session_summaries(&conn, workspace).unwrap_or_default()
    }

    /// 项目聚合列表（projects.list）
    pub fn list_projects(&self) -> Vec<wem_protocol::project::ProjectSummary> {
        let Some(db) = self.exec.db.as_ref() else {
            return Vec::new();
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::list_projects(&conn).unwrap_or_default()
    }

    // ─── 全局操作 ────────────────────────────────────────────

    /// 热重载 agent 配置：读配置 → 重建 providers/registry/hooks → 全部成功才提交。
    /// 两阶段提交：全局配置快照与 registry/hooks 同批替换——任一步失败全部保留旧态
    ///（避免「全局新配置 + 运行时旧状态」的分裂）。生效语义：下一轮执行
    ///（正在跑的不中断）。配置文件的读取是 daemon 的职责，core 不自己读。
    /// 经 ExecContext 的共享句柄替换——全部 Session 立即可见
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
        *self.exec.registry.write().expect("registry lock poisoned") = registry;
        *self.exec.hooks.write().expect("hooks lock poisoned") = hooks;
        *self
            .exec
            .max_sub_agents
            .write()
            .expect("max_sub_agents lock poisoned") = cfg.agent.max_sub_agents;
        *self
            .exec
            .idle_timeout_secs
            .write()
            .expect("idle_timeout_secs lock poisoned") = cfg.agent.idle_timeout_secs;
        Ok(summary)
    }

    pub fn list_models(&self) -> Vec<String> {
        self.exec
            .registry
            .read()
            .expect("registry lock poisoned")
            .list_models()
    }

    pub fn default_model(&self) -> String {
        self.exec
            .registry
            .read()
            .expect("registry lock poisoned")
            .default_model()
            .to_string()
    }

    pub fn stats(&self) -> crate::agent::stats::StatsSnapshot {
        self.exec.stats.snapshot()
    }

    /// 子 agent 的存档消息流（agent_log RPC 用）。纯 DB 查询，不依赖会话内存
    pub fn agent_log(
        &self,
        agent_id: &str,
        n: usize,
    ) -> Result<Vec<wem_protocol::message::Message>, String> {
        Ok(self
            .exec
            .agent_event_log(agent_id)
            .tail(n)?
            .into_iter()
            .filter_map(|e| match e {
                HistoryEvent::MessageAppended { message, .. } => Some(message),
                _ => None,
            })
            .collect())
    }
    // ─── 对外服务窗口（RPC / 直连的会话级入口，一行转发壳）──

    pub async fn start_chat_stream(
        &self,
        id: &str,
        user_msg: String,
        request_id: Option<String>,
        delivery: Option<wem_protocol::session::DeliveryMode>,
        attachments: Vec<String>,
    ) -> Result<(), StartChatError> {
        if !self.load_session(id) {
            return Err(StartChatError::SessionNotFound);
        }
        let session = self
            .get_session(id)
            .ok_or(StartChatError::SessionNotFound)?;
        session
            .start_chat(user_msg, request_id, delivery, attachments)
            .await
    }

    pub async fn abort_session(&self, id: &str) -> Result<(), String> {
        if let Some(session) = self.get_session(id) {
            return session.abort().await;
        }
        Err(format!("session {id} 不存在"))
    }

    /// 列出编辑快照点（session.snapshots RPC；惰性装载后读文件系统）
    pub fn list_snapshots(
        &self,
        id: &str,
    ) -> Option<Vec<(String, crate::agent::sessions::SnapshotManifest)>> {
        if !self.load_session(id) {
            return None;
        }
        self.get_session(id).map(|s| s.list_snapshots())
    }

    /// 列出统一回退点（session.rewind_points RPC）
    pub fn list_rewind_points(&self, id: &str) -> Option<Vec<wem_protocol::session::RewindPoint>> {
        if !self.load_session(id) {
            return None;
        }
        self.get_session(id).map(|s| s.list_rewind_points())
    }

    /// 撤销到快照点（session.rewind RPC）
    pub async fn rewind_to_snapshot(&self, id: &str, point: &str) -> Result<usize, String> {
        if !self.load_session(id) {
            return Err("会话不存在".to_string());
        }
        let session = self
            .get_session(id)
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
        if !self.load_session(id) {
            return Err("会话不存在".to_string());
        }
        let session = self
            .get_session(id)
            .ok_or_else(|| "会话不存在".to_string())?;
        session.rewind_conversation(point_id, reason).await
    }

    /// 终止长任务（session.task_terminate RPC）
    pub async fn terminate_task(&self, id: &str, task_id: &str) -> Result<bool, String> {
        if !self.load_session(id) {
            return Err("会话不存在".to_string());
        }
        let session = self
            .get_session(id)
            .ok_or_else(|| "会话不存在".to_string())?;
        session.terminate_task(task_id).await
    }

    /// 发给指定子 agent（session.send_to_sub_agent RPC）。TUI 观察某个子 agent 时
    /// 输入的目标——与模型的 send_to_sub_agent 工具同一条落地路径（Session::
    /// send_to_sub_agent），透明分流：Running 追加指令 / Idle 派活 / Hibernated 唤醒。
    /// agent_id 可传 id 或名字
    pub async fn send_to_sub_agent(
        &self,
        id: &str,
        agent_id: &str,
        message: &str,
    ) -> Result<(), String> {
        if !self.load_session(id) {
            return Err("会话不存在".to_string());
        }
        let session = self
            .get_session(id)
            .ok_or_else(|| "会话不存在".to_string())?;
        session.send_to_sub_agent(agent_id, message).await
    }

    /// 会话内历史检索（session.search RPC）
    pub fn search_history(&self, id: &str, query: &str, limit: usize) -> Option<Vec<String>> {
        if !self.load_session(id) {
            return None;
        }
        self.get_session(id).map(|s| s.search_history(query, limit))
    }

    /// 列工作目录一层内容（session.list_files RPC）
    pub async fn list_files(
        &self,
        id: &str,
        subdir: Option<&str>,
    ) -> Result<Vec<crate::agent::sessions::types::DirEntryInfo>, String> {
        if !self.load_session(id) {
            return Err("会话不存在".to_string());
        }
        let session = self
            .get_session(id)
            .ok_or_else(|| "会话不存在".to_string())?;
        session.list_files(subdir).await
    }

    /// 读长任务输出（session.task_output RPC；offset = 增量起点）
    pub async fn read_task_output(
        &self,
        id: &str,
        task_id: &str,
        offset: Option<usize>,
    ) -> Result<String, String> {
        if !self.load_session(id) {
            return Err("会话不存在".to_string());
        }
        let session = self
            .get_session(id)
            .ok_or_else(|| "会话不存在".to_string())?;
        session.read_task_output(task_id, offset).await
    }

    pub async fn resolve_permission(
        &self,
        id: &str,
        decision: ApprovalDecision,
    ) -> Result<(), ResolvePermissionError> {
        let session = self
            .get_session(id)
            .ok_or(ResolvePermissionError::SessionNotFound)?;
        session.resolve_permission(decision).await
    }

    /// 回答提问（ask_user；RPC session.resolve_question）。
    /// answers 为 None = 用户放弃（按未回答处理）
    pub async fn resolve_question(
        &self,
        id: &str,
        answers: Option<Vec<wem_protocol::event::QuestionAnswer>>,
    ) -> Result<(), crate::agent::sessions::ResolveQuestionError> {
        let session = self
            .get_session(id)
            .ok_or(crate::agent::sessions::ResolveQuestionError::SessionNotFound)?;
        session.resolve_question(answers).await
    }

    pub async fn update_user_context(
        &self,
        id: &str,
        ctx: UserContext,
    ) -> Result<(), UpdateContextError> {
        let session = self
            .get_session(id)
            .ok_or(UpdateContextError::SessionNotFound)?;
        session.update_user_context(ctx).await
    }

    /// 会话内容（session.get RPC 用）：未激活先装载（load 幂等）→ 消息投影 +
    /// 主 agent 配置。配置随快照返回，客户端恢复会话时据此还原当前模型
    pub async fn session_content(&self, id: &str) -> Option<wem_protocol::session::SessionContent> {
        self.load_session(id);
        let session = self.get_session(id)?;
        Some(wem_protocol::session::SessionContent {
            messages: session.messages().await,
            config: session.config().await,
        })
    }

    /// 会话读模型（session.view RPC 用）。
    pub async fn session_view(&self, id: &str) -> Option<wem_protocol::session::SessionView> {
        self.load_session(id);
        let session = self.get_session(id)?;
        Some(session.view().await)
    }

    /// 冷卸载：只移除内存里的 Session，事件日志、成员登记和任务事实保留在持久层。
    /// 有活跃 Run、排队输入、等待确认或运行中的后台任务时拒绝卸载。
    pub async fn unload_session(&self, id: &str) -> bool {
        let Some(session) = self.get_session(id) else {
            return false;
        };
        if !session.reserve_unload().await {
            return false;
        }
        self.exec.tools.file_tracker().clear_session(id);
        self.exec.tools.task_registry().remove_session(id);
        let Some((_, removed_session)) = self.sessions.remove(id) else {
            session.cancel_unload();
            return false;
        };
        if !std::sync::Arc::ptr_eq(&session, &removed_session) {
            session.cancel_unload();
            self.sessions.insert(id.to_string(), removed_session);
            return false;
        }
        true
    }

    pub async fn list_permissions(
        &self,
        id: &str,
    ) -> Result<Vec<wem_protocol::permission::PermissionRule>, String> {
        let session = self
            .get_session(id)
            .ok_or_else(|| "会话不存在".to_string())?;
        Ok(session.list_permissions().await)
    }

    pub async fn force_compact(&self, id: &str) -> Result<(), String> {
        let session = self
            .get_session(id)
            .ok_or_else(|| "会话不存在".to_string())?;
        session.force_compact().await
    }

    pub async fn set_session_model(&self, id: &str, model: String) -> Result<(), String> {
        let session = self
            .get_session(id)
            .ok_or_else(|| "会话不存在".to_string())?;
        session.set_model(model).await
    }

    /// 会话级思考档位（运行时覆盖；daemon 重启后回到 meta 快照值）
    pub async fn set_session_thinking(
        &self,
        id: &str,
        thinking: Option<String>,
    ) -> Result<(), String> {
        let session = self
            .get_session(id)
            .ok_or_else(|| "会话不存在".to_string())?;
        session.set_thinking(thinking).await?;
        Ok(())
    }

    /// 会话编队枚举（全景视图数据源）。不装载会话（快照语义：不在内存 =
    /// 无主 agent 运行态）
    pub async fn session_roster(&self, id: &str) -> Option<SessionRoster> {
        Some(self.get_session(id)?.roster().await)
    }

    /// 清空对话（session.clear RPC）：落清空边界 + 清内存上下文，二者一次做完
    pub async fn clear_conversation(&self, id: &str) -> Result<(), String> {
        let session = self
            .get_session(id)
            .ok_or_else(|| format!("session {id} 不存在"))?;
        session.clear_conversation().await?;
        Ok(())
    }

    /// 撤回排队输入（session.dequeue RPC；返回文本供客户端回填输入框）
    pub async fn dequeue_input(&self, id: &str, queued_id: &str) -> Result<String, String> {
        if !self.load_session(id) {
            return Err("会话不存在".to_string());
        }
        let session = self
            .get_session(id)
            .ok_or_else(|| "会话不存在".to_string())?;
        session.dequeue_input(queued_id).await
    }

    pub async fn cancel_sub_agent(&self, session_id: &str, agent_id: &str) -> Result<(), String> {
        let session = self
            .get_session(session_id)
            .ok_or_else(|| "会话不存在".to_string())?;
        session.cancel_sub_agent(agent_id).await
    }

    /// 取事件通道（便利转发，等价 get_session(id)?.event_sender()）
    pub fn get_event_sender(&self, id: &str) -> Option<broadcast::Sender<AgentEvent>> {
        self.get_session(id).map(|s| s.event_sender())
    }

    /// 订阅单个会话的实时事件（per-session 通道直订；内存直连实现用）
    pub fn subscribe_session_events(&self, id: &str) -> Option<broadcast::Receiver<AgentEvent>> {
        self.get_event_sender(id).map(|tx| tx.subscribe())
    }
}

/// 删除会话的数据目录（快照、上传、工具大结果都在这里）。
/// id 只允许是单一路径分量，根目录本身永不删除。
fn remove_session_data_dir(id: &str) {
    let sessions_root = wem_protocol::paths::data_root().join("sessions");
    let name = std::path::Path::new(id);
    if id == "." || id == ".." || name.components().count() != 1 {
        tracing::warn!("拒绝删除非法会话数据目录: {id}");
        return;
    }
    let dir = sessions_root.join(name);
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
        assert_eq!(
            rt.config.working_dir,
            wem_protocol::project::assistant_workspace()
        );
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
    async fn session_keeps_tool_policy_without_materializing_the_registry() {
        let mgr = SessionManager::new();
        let expected = vec!["file_read".to_string(), "not_installed_yet".to_string()];
        let id = mgr.create_session(AgentConfig {
            allowed_tools: expected.clone(),
            ..Default::default()
        });

        let runtime = mgr.get_runtime(&id).unwrap();
        assert_eq!(runtime.lock().await.config.allowed_tools, expected);
    }

    #[test]
    fn agent_communication_tools_are_role_directional() {
        let mgr = SessionManager::new();
        let main = crate::agent::tools::AgentToolSet::resolve(
            &mgr.exec.tools,
            crate::agent::tools::ToolRole::Main,
            &[],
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
            assert!(mgr.exec.tools.get(name).is_some(), "{name} 应注册");
            assert!(
                mgr.exec
                    .tools
                    .get(name)
                    .is_some_and(|entry| entry.app_id.is_runtime()),
                "{name} 应是运行时协议操作"
            );
        }
        assert!(
            !mgr.exec
                .tools
                .app_ids()
                .iter()
                .any(|app_id| app_id.is_runtime())
        );

        let sub = crate::agent::tools::AgentToolSet::resolve(
            &mgr.exec.tools,
            crate::agent::tools::ToolRole::SubAgent,
            &[],
        );
        assert!(sub.contains("send_to_main"));
        assert!(!sub.contains("send_to_sub_agent"));
        assert!(!sub.contains("release_agent"));
    }

    /// 排队投递：忙时 start_chat 入队（不拒绝）；abort 清「并入当前轮」的、
    /// 留「等本轮结束」的；取件按档位筛选、其余保序留存
    #[tokio::test]
    async fn busy_send_queues_and_abort_clears_next_step() {
        use crate::agent::runtime::DeliveryTiming;
        use wem_protocol::event::RunState;
        use wem_protocol::session::DeliveryMode;

        let mgr = SessionManager::new();
        let id = mgr.create_session(AgentConfig::default());
        let runtime = mgr.get_runtime(&id).unwrap();
        let session = mgr.get_session(&id).unwrap();

        // 置忙（模拟进行中的轮次）
        runtime.lock().await.set_state(RunState::Running);

        // 缺省投递 = 等本轮结束；显式 steer = 并入当前轮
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
        {
            let rt = runtime.lock().await;
            assert_eq!(rt.pending.len(), 2, "两条都进同一条待投递队列");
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
        }

        // abort：「并入当前轮」的作废、「等本轮结束」的保留
        session.abort().await.unwrap();
        {
            let mut rt = runtime.lock().await;
            assert_eq!(rt.pending.len(), 1, "steer 被 abort 清掉");
            assert_eq!(
                rt.pending[0].timing,
                DeliveryTiming::NextTurn,
                "followUp 保留"
            );
            // 取件按档位筛选
            let drained = rt.claim_next_turn();
            assert_eq!(drained.len(), 1);
            assert_eq!(drained[0].message.text_content(), Some("later task"));
            assert!(rt.claim_next_turn().is_empty(), "再 claim 为空");
        }
    }

    #[tokio::test]
    async fn event_forwarding_aggregates_and_exits_with_room() {
        let mgr = SessionManager::new();
        let a = mgr.create_session(AgentConfig::default());
        let b = mgr.create_session(AgentConfig::default());
        let mut all = mgr.subscribe_all_events();

        mgr.get_session(&a)
            .unwrap()
            .event_sender()
            .send(AgentEvent::RunSettled)
            .unwrap();
        mgr.get_session(&b)
            .unwrap()
            .event_sender()
            .send(AgentEvent::TextDelta { text: "x".into() })
            .unwrap();

        let (room_a, _, _) = all.recv().await.unwrap();
        let (room_b, _, _) = all.recv().await.unwrap();
        assert!(room_a == a || room_a == b);
        assert_ne!(room_a, room_b);

        // 销毁 a：per-session 通道关闭，转发任务退出（用事件探针验证 a 不再投递）
        mgr.destroy_session(&a);
        mgr.get_session(&b)
            .unwrap()
            .event_sender()
            .send(AgentEvent::RunSettled)
            .unwrap();
        let (session, _, _) = tokio::time::timeout(std::time::Duration::from_secs(1), all.recv())
            .await
            .expect("b 的转发任务仍在投递")
            .unwrap();
        assert_eq!(session, b);
    }

    /// 房间模型不变量：会话建好即含主 agent；销毁后表移除
    #[tokio::test]
    async fn room_always_contains_main() {
        let mgr = SessionManager::new();
        let id = mgr.create_session(AgentConfig::default());
        let session = mgr.get_session(&id).unwrap();
        assert_eq!(session.sub_count(), 0);
        assert!(session.main_agent.runtime.is_some());
        drop(session);
        assert!(mgr.destroy_session(&id));
    }

    #[tokio::test]
    async fn destroy_removes_session_data_dir() {
        let mgr = SessionManager::new();
        let id = mgr.create_session(AgentConfig::default());
        let dir = wem_protocol::paths::data_root().join("sessions").join(&id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("probe"), b"x").unwrap();

        assert!(mgr.destroy_session(&id));
        assert!(!dir.exists(), "会话销毁后数据目录应被删除");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 会话快照带运行时配置：快照读的是「会话当前在用的模型」（set_model 改的
    /// 就是这个字段），客户端据此恢复——而不必依赖全局默认
    #[tokio::test]
    async fn session_content_carries_current_model() {
        let mgr = SessionManager::new();
        let id = mgr.create_session(AgentConfig {
            model: "m-a".into(),
            ..Default::default()
        });
        let snap = mgr.session_content(&id).await.expect("会话应可快照");
        assert_eq!(snap.config.model, "m-a");
        // 运行期改配置（等价 set_model 的效果）→ 快照跟着变
        mgr.get_runtime(&id).unwrap().lock().await.config.model = "m-b".into();
        let snap = mgr.session_content(&id).await.unwrap();
        assert_eq!(snap.config.model, "m-b");
    }

    #[tokio::test]
    async fn session_view_carries_roster_and_queue() {
        let mgr = SessionManager::new();
        let id = mgr.create_session(AgentConfig::default());
        let runtime = mgr.get_runtime(&id).unwrap();
        runtime.lock().await.enqueue(
            crate::agent::runtime::DeliveryTiming::NextTurn,
            "q1".into(),
            wem_protocol::message::Message::user("queued"),
        );

        let view = mgr.session_view(&id).await.expect("会话应有读模型");
        assert_eq!(view.session_id, id);
        assert_eq!(view.roster.main_agent.id, "main");
        assert_eq!(view.queued_inputs.len(), 1);
        assert_eq!(view.queued_inputs[0].text, "queued");
    }

    #[tokio::test]
    async fn unload_session_requires_idle() {
        use wem_protocol::event::RunState;

        let mgr = SessionManager::new();
        let id = mgr.create_session(AgentConfig::default());
        let runtime = mgr.get_runtime(&id).unwrap();
        runtime.lock().await.set_state(RunState::Running);
        assert!(!mgr.unload_session(&id).await);

        runtime.lock().await.set_state(RunState::Idle);
        assert!(mgr.unload_session(&id).await);
        assert!(mgr.get_session(&id).is_none());
    }

    #[tokio::test]
    async fn rewind_point_binds_snapshot_and_restores_conversation()
    -> Result<(), Box<dyn std::error::Error>> {
        let mgr = SessionManager::with_db(
            crate::repo::init_memory_db(),
            wem_protocol::context::ContextPolicy::default(),
            crate::agent::provider::ModelRegistry::empty(),
            crate::agent::tools::ToolRegistry::new(),
            crate::agent::hooks::HookEngine::new(Vec::new()),
            10,
            300,
        );
        let id = mgr.create_session(AgentConfig::default());
        let session = mgr.get_session(&id).unwrap();
        let history = session.agent_event_log();

        history.append(&HistoryEvent::message(
            wem_protocol::message::Message::user("帮我改文件"),
        ))?;
        history.append(&HistoryEvent::message(
            wem_protocol::message::Message::assistant("已经改完"),
        ))?;

        let dir = std::env::temp_dir().join(format!("wem_rewind_bind_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.txt");
        std::fs::write(&file, "original").unwrap();

        let store = crate::agent::sessions::SnapshotStore::new(&id);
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
        let effective = history.derive_messages()?;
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
        std::fs::remove_dir_all(wem_protocol::paths::data_root().join("sessions").join(&id)).ok();
        Ok(())
    }

    #[tokio::test]
    async fn rewind_rejects_running_conversation() {
        let mgr = SessionManager::new();
        let id = mgr.create_session(AgentConfig::default());
        let runtime = mgr.get_runtime(&id).unwrap();
        runtime
            .lock()
            .await
            .set_state(wem_protocol::event::RunState::Running);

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
            wem_protocol::context::ContextPolicy::default(),
            crate::agent::provider::ModelRegistry::empty(),
            crate::agent::tools::ToolRegistry::new(),
            crate::agent::hooks::HookEngine::new(Vec::new()),
            10,
            300,
        );
        let id = mgr.create_session(AgentConfig::default());

        assert!(mgr.unload_session(&id).await);
        assert!(mgr.load_session(&id));
        assert!(mgr.session_content(&id).await.is_some());
    }

    #[tokio::test]
    async fn config_update_changes_agent_state_without_writing_dialogue_log() {
        let db = crate::repo::init_memory_db();
        let mgr = SessionManager::with_db(
            db.clone(),
            wem_protocol::context::ContextPolicy::default(),
            crate::agent::provider::ModelRegistry::empty(),
            crate::agent::tools::ToolRegistry::new(),
            crate::agent::hooks::HookEngine::new(Vec::new()),
            10,
            300,
        );
        let id = mgr.create_session(AgentConfig::default());
        mgr.set_session_thinking(&id, Some("high".into()))
            .await
            .unwrap();

        let session = mgr.get_session(&id).unwrap();
        assert!(session.agent_event_log().tail(10).unwrap().is_empty());
        let config = crate::repo::agent_repo::get_config(&db, &format!("main-{id}")).unwrap();
        assert_eq!(config.thinking.as_deref(), Some("high"));
    }
}
