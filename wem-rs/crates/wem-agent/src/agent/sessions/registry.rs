//! SessionRegistry — 会话表 + 生命周期 + 装配点 + 全局资源与全局操作
//!
//! 本文件是 SessionRegistry 概念里「集合」的那一半，按分栏组织：
//! - 会话表与生命周期：create / load（惰性装载）/ get / destroy / unload（显式与
//!   闲置）/ list，外加卸载后停泊的会话通道
//! - 装配：构造 SessionDeps 与 Session 私有执行资源
//! - 全局操作：reload_config / list_models / stats
//!
//! 单个会话自己的事 Session 答（session.rs）；RPC / 直连的会话级入口（装载 +
//! 错误翻译 + 落到 Session）在 commands.rs；监听循环在 watchers.rs（独立函数）、
//! 工具回调路由在 control.rs。设计要点：
//! - 创建写入 agents 当前状态；列表索引行等首条用户消息才物化
//! - 冷启动：daemon 重启后不预装载任何会话；load_session 按需从消息历史派生
//! - 闲置：超过 idle_timeout 没人碰、又没有活没做完的会话，由维护循环换出内存；
//!   通道停泊在这里、订阅不断，下次有人来按需重建并认领
//! - 崩溃中断：轮次边界不写日志，按消息序列尾部推断

use std::sync::Arc;
use std::time::Duration;

use dashmap::DashMap;
use tokio::sync::Mutex;

use crate::agent::context::{ContextLimits, ContextPolicy};
use crate::agent::event_stream::AgentEventStream;
use crate::agent::runtime::config::AgentConfig;
use crate::agent::settings::AgentSettings;
use crate::repo::agent_repo::main_agent_key;

use super::catalog::SessionCatalog;
use super::channels::SessionChannels;
use super::control::SessionControl;
use super::session::Session;
use super::session_deps::SessionDeps;
use super::types::ReloadSummary;
use crate::agent::runtime::AgentRuntime;

use crate::repo::session_repo::SessionSummary;

/// 停泊表的容量。停泊只为还挂着的订阅者存在，正常用法下它就是「一条连接打开过、
/// 且此刻闲置」的会话数；没有上限的话，一个只订阅不退订的客户端能让它无限长。
/// 每份停泊通道带着一条实时广播缓冲（256 槽，按整条事件的大小预留）和一个
/// 补发环（512 条），合计百 KB 出头——128 份封顶在十几 MB。到了上限就不卸载
///（会话照常驻留），而不是挤掉别人的通道：被挤掉的订阅者会静默失联，宁可
/// 少省这一份内存
const PARKED_CHANNELS_LIMIT: usize = 128;

/// SessionRegistry 从全局配置接收的运行参数。
#[derive(Debug, Clone)]
pub struct SessionRegistryConfig {
    pub global_policy: ContextPolicy,
    pub context_limits: ContextLimits,
    pub max_sub_agents: usize,
    pub idle_timeout_secs: u64,
}

impl Default for SessionRegistryConfig {
    fn default() -> Self {
        Self {
            global_policy: ContextPolicy::default(),
            context_limits: ContextLimits::default(),
            max_sub_agents: 10,
            idle_timeout_secs: 300,
        }
    }
}

impl From<&AgentSettings> for SessionRegistryConfig {
    fn from(settings: &AgentSettings) -> Self {
        Self {
            global_policy: settings.context_policy.clone(),
            context_limits: settings.context_limits,
            max_sub_agents: settings.max_sub_agents,
            idle_timeout_secs: settings.idle_timeout_secs,
        }
    }
}

pub struct SessionRegistry {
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
    /// 卸载后留下的会话通道（事件流 + 元数据），按会话 id。订阅归连接所有，
    /// 不随 Session 对象消亡：停泊在这里，会话重建时认领（同一个纪元、序号
    /// 接着走），没人订阅的由维护循环回收。表里的会话一定不在内存里
    ///（装载的第一步就是把它认领走）
    parked: DashMap<String, SessionChannels>,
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

impl SessionRegistry {
    pub(crate) fn commands(&self) -> super::commands::SessionCommandService<'_> {
        super::commands::SessionCommandService::new(self)
    }

    /// 无 DB 构造（测试/内存）：空配置
    pub fn new() -> Self {
        Self::assemble(
            None,
            SessionRegistryConfig::default(),
            wem_agent_core::model::ModelRegistry::empty(),
            crate::agent::tools::ToolRegistry::new(),
            crate::agent::hook::HookEngine::new(Vec::new()),
        )
    }

    /// 带 DB + 配置构造（daemon）：启动时修复未闭合 loop，不做预装载（冷启动）。
    /// global_policy 来自 wem.json [agent].context_policy；registry/tools/hooks
    /// 是起执行的全局资源，一并归装配源
    pub fn with_db(
        db: crate::repo::Db,
        config: SessionRegistryConfig,
        registry: wem_agent_core::model::ModelRegistry,
        tools: crate::agent::tools::ToolRegistry,
        hooks: crate::agent::hook::HookEngine,
    ) -> Self {
        Self::assemble(Some(db), config, registry, tools, hooks)
    }

    fn assemble(
        db: Option<crate::repo::Db>,
        config: SessionRegistryConfig,
        registry: wem_agent_core::model::ModelRegistry,
        tools: crate::agent::tools::ToolRegistry,
        hooks: crate::agent::hook::HookEngine,
    ) -> Self {
        let catalog = SessionCatalog::new();
        // 会话域的 agent 工具在装配期注册：构造时捕获控制回调，
        // 不经 ToolContext——工具系统对子 agent 的知识为零。
        // 注册必须发生在 registry 被 Arc 共享之前
        let control: Arc<dyn super::agent_tools::AgentControl> =
            Arc::new(SessionControl(catalog.shared_map()));
        // 具体工具由业务装配：平台不注册任何工具，这里把内置工具一次补齐
        // （daemon 交来的空注册表在 Arc 共享之前长成完整工具箱）
        super::super::tools::builtin::register(&tools);
        super::agent_tools::register_agent_tools(&tools, control);
        let deps = SessionDeps {
            db,
            models: Arc::new(std::sync::RwLock::new(registry)),
            tools: Arc::new(tools),
            hooks: Arc::new(std::sync::RwLock::new(hooks)),
            stats: Arc::new(crate::agent::tool_stats::AgentStats::new()),
            global_policy: config.global_policy,
            context_limits: Arc::new(std::sync::RwLock::new(config.context_limits)),
            max_sub_agents: Arc::new(std::sync::RwLock::new(config.max_sub_agents)),
            idle_timeout_secs: Arc::new(std::sync::RwLock::new(config.idle_timeout_secs)),
            prompt: Arc::new(crate::agent::sessions::prompt_text::DefaultPrompt),
            probe: Arc::new(crate::agent::folder::GitProbe),
        };
        Self {
            catalog,
            session_gates: Arc::new(DashMap::new()),
            gates_active: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            parked: DashMap::new(),
            deps,
        }
    }

    // ─── 会话表句柄（watchers / control 并发访问用）──────────

    pub fn sessions_map(&self) -> Arc<DashMap<String, Arc<Session>>> {
        self.catalog.shared_map()
    }

    /// 空闲多久自动释放内存（热重载共享）：子 Agent 休眠与会话闲置卸载共用
    /// 这一个数——两件事说的是同一句话「闲着就别占内存」
    pub fn idle_timeout(&self) -> Duration {
        Duration::from_secs(
            *self
                .deps
                .idle_timeout_secs
                .read()
                .unwrap_or_else(|e| e.into_inner()),
        )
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
            let ws = wem_layout::assistant_working_dir();
            std::fs::create_dir_all(&ws).map_err(|e| format!("创建全局助手工作目录失败：{e}"))?;
            config.working_dir = ws;
        }
        let main_agent_id = main_agent_key(&id);
        if let Some(db) = self.deps.db.as_ref() {
            crate::repo::agent_repo::insert_main(db, &main_agent_id, &id, &config)
                .map_err(|e| format!("保存主 Agent 配置失败：{e}"))?;
        }
        let folder = Session::derive_folder(&config);
        self.assemble_session(
            id.clone(),
            config,
            folder,
            Vec::new(),
            SessionChannels::fresh(self.new_main_stream(&id)),
        );
        Ok(id)
    }

    /// 主 Agent 的事件流：带着主 Agent 账本的入口，补发工具事件时回账本取正文
    fn new_main_stream(&self, session_id: &str) -> AgentEventStream {
        AgentEventStream::new_with_ledger(
            session_id,
            crate::agent::sessions::MAIN_AGENT_ID,
            self.deps
                .main_agent_message_log(&main_agent_key(session_id), session_id)
                .tool_call_ledger(),
        )
    }

    /// 装配会话（create/load 共用）：配置规整后的 AgentConfig + 重放产物 →
    /// 建 runtime + 起事件转发 + 入表。通道随传入的来：新会话是全新的纪元，
    /// 重建的会话认领停泊的那一份。交回的通道里还剩没被认领的子 Agent 流，
    /// 由调用方接着交给成员恢复
    fn assemble_session(
        &self,
        id: String,
        config: AgentConfig,
        folder: Option<String>,
        viewed: Vec<crate::agent::ledger::LedgerMessage>,
        channels: SessionChannels,
    ) -> SessionChannels {
        let session_cancel = tokio_util::sync::CancellationToken::new();
        let main_agent_id = main_agent_key(&id);
        let event_tx = channels.main();
        let metadata_tx = channels.metadata();
        let (execution, tasks, background, inbox) =
            self.deps.session_execution(id.clone(), metadata_tx.clone());
        let artifacts =
            Arc::new(crate::agent::sessions::artifact_store::SessionArtifactStore::new(&id));
        let snapshots = Arc::new(crate::agent::sessions::SnapshotStore::new(&id));
        let deps = self.deps.runtime_deps(
            Arc::new(event_tx.clone()),
            self.deps.main_persist_fn(main_agent_id.clone(), id.clone()),
            self.deps
                .main_input_persist_fn(main_agent_id.clone(), id.clone()),
            execution.clone(),
            artifacts.clone(),
            snapshots.clone(),
            session_cancel.clone(),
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
            tasks,
            inbox,
            background,
            artifacts,
            snapshots,
            deps: self.deps.clone(),
        }));
        session.start_task_notifications();
        session.watch_tool_changes();
        self.catalog.insert(id, session);
        channels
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

    /// 会话门内的事务体。调用方负责持有本次 SessionTicket 的互斥锁；
    /// 事务的所有提前返回都由 ticket 的 Drop 收口。
    fn load_session_locked(&self, id: &str) -> bool {
        let Some(db) = self.deps.db.as_ref() else {
            return false;
        };
        // 索引行存在（正常）或有消息历史（孤儿：创建后从未发消息、索引行缺）都
        // 装载；孤儿顺带补物化——重启后的 /resume 从此够得到它
        let indexed = match crate::repo::session_repo::exists(db, id) {
            Ok(indexed) => indexed,
            Err(error) => {
                tracing::error!(session = %id, %error, "装载会话：读取索引失败");
                return false;
            }
        };
        let main_agent_id = main_agent_key(id);
        let has_config = crate::repo::agent_repo::exists(db, &main_agent_id);
        let stored_folder = match crate::repo::session_repo::session_folder(db, id) {
            Ok(None) => None,
            Ok(Some(folder)) => Some((!folder.is_empty()).then_some(folder)),
            Err(error) => {
                tracing::error!(session = %id, %error, "装载会话：读取会话归属失败");
                return false;
            }
        };
        let has_messages = match crate::repo::session_repo::has_messages(db, &main_agent_id) {
            Ok(has_messages) => has_messages,
            Err(error) => {
                tracing::error!(session = %id, %error, "装载会话：读取消息存在性失败");
                return false;
            }
        };
        let orphan = !indexed && (has_config || has_messages);
        if !indexed && !orphan {
            return false;
        }
        if orphan
            && let Err(error) = crate::repo::session_repo::materialize(
                db,
                &main_agent_id,
                id,
                &crate::time::now_iso(),
            )
        {
            // 物化失败不阻断装载（会话本体可用），但索引行仍缺——留痕：
            // 重启后 /resume 依旧看不到它，排查至少有迹可循
            tracing::warn!(session = %id, %error, "孤儿会话索引物化失败：装载继续，列表暂缺此会话");
        }
        // 恢复 = 从表实例化：当前配置表恢复配置；日志派生失败时拒绝装载，
        // 不把坏流伪装成空会话
        let history = self.deps.main_agent_message_log(&main_agent_id, id);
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
        let folder = stored_folder.unwrap_or_else(|| Session::derive_folder(&config));
        // 认领放在最后一步：前面任何一步失败时停泊的通道原地没动，订阅者不受影响
        let channels = self.unpark_channels(id);
        let channels = self.assemble_session(id.to_string(), config, folder, viewed, channels);
        let Some(session) = self.get_session(id) else {
            return false;
        };
        session.background.restore_history(&background_rows);
        session.restore_sub_agents(agent_rows, channels);
        // 会话回到了内存：名册可能与卸载前不一样（子 Agent 以休眠态恢复），
        // 推一次全量让还挂着的订阅者对齐
        session.signal_metadata();
        tracing::info!("会话 {id} 惰性装载完成");
        true
    }

    /// 认领停泊的通道；没有（第一次装载，或停泊流已经被回收）就当新会话建。
    /// 幂等：两种来源对调用方没有差别
    fn unpark_channels(&self, id: &str) -> SessionChannels {
        self.parked
            .remove(id)
            .map(|(_, channels)| channels)
            .unwrap_or_else(|| SessionChannels::fresh(self.new_main_stream(id)))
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
    /// 退休即进程退出，任务监视随之消失。
    /// 不写这条，模型下一轮只会看到 interrupted 状态位，却不知道任务为什么没了。
    /// 返回写入的任务总数。
    pub fn note_interrupted_tasks(&self) -> usize {
        self.catalog
            .list()
            .iter()
            .map(|session| session.note_tasks_interrupted_by_retirement())
            .sum()
    }

    /// 闲置回收一轮：闲置满 idle、且此刻可以卸载的会话全部换出内存，返回换出的
    /// 个数。顺手回收没人订阅的停泊通道。由维护循环调用（watchers）
    ///
    /// 门外先粗筛，进门再复查一遍：收集句柄到拿到门之间，这个会话可能刚被人
    /// 碰过、被别的路径卸掉或销毁。「可以卸载」（没有 Run、没有排队输入、没有
    /// 在途的写入与没到点的提醒）由卸载自己在写租约下判，这里不重复
    pub async fn unload_idle_sessions(&self, idle: Duration) -> usize {
        let mut unloaded = 0;
        for session in self.catalog.list() {
            if !session.is_idle_for(idle).await {
                continue;
            }
            let ticket = self.begin_session_gate(&session.id);
            let _gate = ticket.lock().await;
            let still_resident = self
                .get_session(&session.id)
                .is_some_and(|current| Arc::ptr_eq(&current, &session));
            if !still_resident || !session.is_idle_for(idle).await || !self.has_parking_slot() {
                continue;
            }
            if self.unload_loaded_session(session.clone()).await {
                tracing::info!(
                    session = %session.id,
                    "会话闲置卸载：runtime 已释放、通道停泊，下次访问时从库重建"
                );
                unloaded += 1;
            }
        }
        self.prune_parked_channels();
        unloaded
    }

    /// 停泊表还有没有位置（满了就不卸载，见 PARKED_CHANNELS_LIMIT）
    fn has_parking_slot(&self) -> bool {
        self.parked.len() < PARKED_CHANNELS_LIMIT
    }

    /// 回收没人看的停泊通道：停泊只为还挂着的订阅者存在，接收端没了它就没有
    /// 存在的理由
    fn prune_parked_channels(&self) {
        self.parked.retain(|_, channels| channels.has_subscribers());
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
        // 已经进入关闭流程的会话也照样往下销毁：并发的销毁已被会话门排掉，
        // 这里要的是把持久事实删干净，不是抢「谁先关」
        let _ = session.begin_closing();
        let mut agent_ids = session.member_ids();
        session.shutdown().await;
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
        if let Some(db) = self.deps.db.as_ref()
            && let Err(error) = crate::repo::session_repo::delete_session_facts(db, &id, &agent_ids)
        {
            tracing::error!(session = %id, %error, "会话事实删除失败，内存实例仍会摘除");
            facts_deleted = false;
        }
        // 删除失败也要摘除内存实例：此时它已 closing、令牌已取消、后台已 shutdown，
        // 留在表里就是僵尸（装载被拒、投递无门，用户只能反复点销毁）。摘掉之后
        // 重试销毁会走冷路径 destroy_persistent_session，把残留事实再删一次
        let removed = self
            .catalog
            .remove_if(&id, |_, current| std::sync::Arc::ptr_eq(current, &session))
            .is_some();
        // 会话从此不存在：停泊的通道一并撤掉，订阅者收到通道关闭
        self.parked.remove(&id);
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
        let indexed = match crate::repo::session_repo::exists(db, id) {
            Ok(indexed) => indexed,
            Err(error) => {
                tracing::error!(session = %id, %error, "冷会话销毁：读取索引失败");
                return false;
            }
        };
        let has_main = crate::repo::agent_repo::exists(db, &main_agent_id);
        let has_messages = match crate::repo::session_repo::has_messages(db, &main_agent_id) {
            Ok(has_messages) => has_messages,
            Err(error) => {
                tracing::error!(session = %id, %error, "冷会话销毁：读取消息存在性失败");
                return false;
            }
        };
        if !indexed && !has_main && !has_messages && !has_agents && !has_background {
            return false;
        }
        if let Err(error) = crate::repo::session_repo::delete_session_facts(db, id, &agent_ids) {
            tracing::error!(session = %id, %error, "冷会话事实删除失败");
            return false;
        }
        // 会话从此不存在：停泊的通道一并撤掉，订阅者收到通道关闭
        self.parked.remove(id);
        remove_session_data_dir(id);
        true
    }

    /// 冷卸载：只把 Session 移出内存，消息历史、成员登记和任务事实保留在持久层；
    /// 事件流与元数据通道停泊到会话表名下，订阅不断。
    /// 有活跃 Run、排队输入、等待确认、运行中的后台任务或没到点的提醒时拒绝卸载。
    pub async fn unload_session(&self, id: &str) -> bool {
        let ticket = self.begin_session_gate(id);
        let _gate = ticket.lock().await;
        let Some(session) = self.get_session(id) else {
            return false;
        };
        self.unload_loaded_session(session).await
    }

    /// 卸载的事务体（调用方持有会话门）：关门 → 排干在途读者 → 收摊后台 →
    /// 摘出会话表 → 通道停泊。显式卸载与闲置卸载共用，差别只在进门之前的判据
    async fn unload_loaded_session(&self, session: Arc<Session>) -> bool {
        let id = session.id.clone();
        let Some(closing) = session.try_close().await else {
            return false;
        };
        // 写锁只用来「排干在途读者」：拿到它即已达标，closing 标志本身
        // 会挡住后来者（work_lease 取锁后会二次检查该标志）。
        // 继续持锁去 await shutdown() 会让之后每个读者永久排不上队。
        // 通知循环正是这样被饿死，表现是任务完成不再有人被叫醒，而运行中的一轮照常
        drop(closing);
        // 会话在内存里的东西全部收摊。还挂着的后台维护（在途的后台压缩）随之
        // 取消：不取消的话它攥着旧的上下文管理器跑到超时，为一个没人要的
        // 结果继续花 token
        session.session_cancel.cancel();
        session.background.shutdown().await;
        let channels = session.channels().await;
        let Some((_, removed_session)) = self
            .catalog
            .remove_if(&id, |_, current| Arc::ptr_eq(current, &session))
        else {
            session.reopen();
            return false;
        };
        self.parked.insert(id, channels);
        removed_session.stop_task_notifications();
        drop(removed_session);
        true
    }

    /// 等这个会话正在进行的生命周期事务（装载 / 卸载 / 销毁）在门里收尾。
    /// 命令入口撞上一个正在关闭的会话时用它：等卸载做完，再从库重建一份接活
    pub(crate) async fn wait_for_session_gate(&self, id: &str) {
        let ticket = self.begin_session_gate(id);
        drop(ticket.lock().await);
    }

    // ─── 信息查询（DB 索引行）────────────────────────────────

    /// 会话摘要列表（DB 索引行；folder 过滤：None=全部）
    pub fn list_session_summaries(&self, folder: Option<&str>) -> Vec<SessionSummary> {
        let Some(db) = self.deps.db.as_ref() else {
            return Vec::new();
        };
        crate::repo::session_repo::list_session_summaries(db, folder).unwrap_or_default()
    }

    /// 文件夹聚合列表（folders.list）
    pub fn list_folders(&self) -> Vec<crate::repo::session_repo::FolderSummary> {
        let Some(db) = self.deps.db.as_ref() else {
            return Vec::new();
        };
        crate::repo::session_repo::list_folders(db).unwrap_or_default()
    }

    // ─── 全局操作 ────────────────────────────────────────────

    /// 热重载 agent 配置：读配置 → 重建 providers/registry/hooks → 全部成功才提交。
    /// 两阶段提交：全局配置快照与 registry/hooks 同批替换——任一步失败全部保留旧态
    ///（避免「全局新配置 + 运行时旧状态」的分裂）。生效语义：下一轮执行
    ///（正在跑的不中断）。配置文件的读取是 daemon 的职责，core 不自己读。
    /// 经 SessionDeps 的共享句柄替换——全部 Session 立即可见
    pub fn reload_config(&self, cfg: &AgentSettings) -> Result<ReloadSummary, String> {
        let registry = crate::agent::endpoints::build_registry(cfg, self.deps.prompt.as_ref())?;
        let summary = ReloadSummary {
            default_model: registry.default_model().to_string(),
            default_provider: registry
                .default_entry()
                .map(|e| e.info.id.clone())
                .unwrap_or_default(),
            provider_count: registry.provider_count(),
            max_tokens: cfg.max_tokens,
        };
        let hooks = crate::agent::hook::HookEngine::new(cfg.hooks.clone());
        // 提交阶段（构建全成之后才开始动状态）
        *self.deps.models.write().unwrap_or_else(|e| e.into_inner()) = registry;
        *self.deps.hooks.write().unwrap_or_else(|e| e.into_inner()) = hooks;
        *self
            .deps
            .max_sub_agents
            .write()
            .unwrap_or_else(|e| e.into_inner()) = cfg.max_sub_agents;
        *self
            .deps
            .idle_timeout_secs
            .write()
            .unwrap_or_else(|e| e.into_inner()) = cfg.idle_timeout_secs;
        *self
            .deps
            .context_limits
            .write()
            .unwrap_or_else(|e| e.into_inner()) = cfg.context_limits;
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

    pub fn stats(&self) -> crate::agent::tool_stats::StatsSnapshot {
        self.deps.stats.snapshot()
    }
}

/// 删除会话的数据目录（快照、上传、工具大结果都在这里）。
/// id 只允许是单一路径分量，根目录本身永不删除。
fn remove_session_data_dir(id: &str) {
    let sessions_root = wem_layout::sessions_root();
    let name = std::path::Path::new(id);
    if id == "." || id == ".." || name.components().count() != 1 {
        tracing::warn!("拒绝删除非法会话数据目录: {id}");
        return;
    }
    let dir = wem_layout::session_dir(id);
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

impl Default for SessionRegistry {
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
        // 这个用例会建 ~/.wem/workspace，先把家目录与数据根指到临时目录
        crate::tests::init_test_data_root();
        let mgr = SessionRegistry::new();

        // 助手：请求方 even 带了 working_dir 也被忽略（锚点由 daemon 统一决定）
        let id = mgr
            .create_session(AgentConfig {
                is_global: true,
                working_dir: std::path::PathBuf::from("C:/somewhere/else"),
                ..Default::default()
            })
            .expect("create session");

        let runtime = mgr.get_session(&id).unwrap().runtime();
        let rt = runtime.lock().await;
        assert!(rt.config.is_global);
        assert_eq!(rt.config.working_dir, wem_layout::assistant_working_dir());
        drop(rt);
        // 锚点目录确实落盘
        assert!(wem_layout::assistant_working_dir().is_dir());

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
        let mgr = SessionRegistry::new();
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
        use crate::agent::tools::ToolSurface;
        let mgr = SessionRegistry::new();
        let main_names = crate::agent::sessions::agent_tools::SessionToolSurface.names(
            crate::agent::runtime::AgentKind::Main,
            &[],
            &mgr.deps.tools,
        );
        let main =
            crate::agent::tools::AgentToolSet::resolve(&mgr.deps.tools, &main_names, &[], &[], 0);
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

        let sub_names = crate::agent::sessions::agent_tools::SessionToolSurface.names(
            crate::agent::runtime::AgentKind::Sub,
            &[],
            &mgr.deps.tools,
        );
        let sub =
            crate::agent::tools::AgentToolSet::resolve(&mgr.deps.tools, &sub_names, &[], &[], 0);
        assert!(sub.contains("send_to_main"));
        assert!(!sub.contains("send_to_sub_agent"));
        assert!(!sub.contains("release_agent"));
    }

    /// 子 agent 继承的是一份改名前的旧白名单（会话配置持久化了当时的
    /// 工具集快照，里面写的是 file_read 一类旧名）。
    /// 求交前必须归一到规范名。
    /// 否则旧名被字面剔除，子 agent 丢掉读文件工具。
    /// 实测八个子 agent 里五个报「没有 read_file」的根因就在这里。
    /// 回传通道不受白名单裁剪，在真实装配下同样要在。
    #[test]
    fn sub_agent_with_stale_allowlist_keeps_core_tools() {
        use crate::agent::tools::ToolSurface;
        let mgr = SessionRegistry::new();
        let stale = vec!["file_read".to_string(), "file_write".to_string()];
        let names = crate::agent::sessions::agent_tools::SessionToolSurface.names(
            crate::agent::runtime::AgentKind::Sub,
            &stale,
            &mgr.deps.tools,
        );
        let set =
            crate::agent::tools::AgentToolSet::resolve(&mgr.deps.tools, &names, &stale, &[], 0);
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
    async fn agent_events_are_isolated_by_explicit_subscription() {
        let mgr = SessionRegistry::new();
        let a = mgr
            .create_session(AgentConfig::default())
            .expect("create session a");
        let b = mgr
            .create_session(AgentConfig::default())
            .expect("create session b");
        let mut events_a = mgr.get_event_sender(&a).unwrap().subscribe();
        let mut events_b = mgr.get_event_sender(&b).unwrap().subscribe();

        mgr.get_session(&a).unwrap().event_sender().send(
            crate::agent::events::AgentUpdate::RunSettled {
                outcome: crate::agent::ledger::RunOutcome::Completed,
            },
        );
        mgr.get_session(&b)
            .unwrap()
            .event_sender()
            .send(crate::agent::events::AgentUpdate::TextDelta { text: "x".into() });

        let event_a = events_a.recv().await.unwrap();
        let event_b = events_b.recv().await.unwrap();
        assert_eq!(event_a.scope_id, a);
        assert_eq!(event_b.scope_id, b);
        assert_eq!(event_a.agent_id, "main");
        assert_eq!(event_b.agent_id, "main");
    }

    /// daemon 退休前的交代：仍在跑的后台任务要留下「被中断」的历史说明。
    /// 否则下一轮模型只看到 interrupted 状态位，不知道任务为什么没有结果
    #[tokio::test]
    async fn retirement_notes_interrupted_tasks() {
        let mgr = SessionRegistry::new();
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        let session = mgr.get_session(&id).unwrap();
        let _guard =
            session
                .tasks
                .clone()
                .spawn(wem_agent_core::agent::background::BackgroundSpawn {
                    agent_id: "main".into(),
                    kind: wem_agent_core::agent::background::BackgroundKind::background_command(),
                    summary: "cargo test".into(),
                    output: None,
                    stop: None,
                    deadline: None,
                });

        assert_eq!(
            mgr.note_interrupted_tasks(),
            1,
            "一个进行中任务应写一条说明"
        );
    }

    #[tokio::test]
    async fn destroy_removes_session_data_dir() {
        // 这个用例真的往数据根里建目录，先把它指到临时目录
        crate::tests::init_test_data_root();
        let mgr = SessionRegistry::new();
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        let dir = wem_layout::session_dir(&id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("probe"), b"x").unwrap();

        assert!(mgr.destroy_session(&id).await);
        assert!(!dir.exists(), "会话销毁后数据目录应被删除");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn unload_session_requires_idle() {
        use crate::agent::runtime::AgentRunState;

        let mgr = SessionRegistry::new();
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
    async fn unload_then_load_restores_persisted_session() {
        let mgr = registry_with_db();
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");

        assert!(mgr.unload_session(&id).await);
        assert!(mgr.load_session(&id).await);
        assert!(mgr.session_snapshot(&id).await.is_ok());
    }

    fn registry_with_db() -> SessionRegistry {
        SessionRegistry::with_db(
            crate::repo::init_memory_db(),
            SessionRegistryConfig::default(),
            wem_agent_core::model::ModelRegistry::empty(),
            crate::agent::tools::ToolRegistry::new(),
            crate::agent::hook::HookEngine::new(Vec::new()),
        )
    }

    /// 卸载不断订阅：卸载前挂上的接收端，在会话换出内存、再从库重建之后照常
    /// 收事件——同一个纪元、序号接着走，断线补发还补得到卸载前的那一条
    #[tokio::test]
    async fn unloading_parks_the_channels_and_a_reload_continues_the_same_stream() {
        let mgr = registry_with_db();
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        let mut events = mgr
            .subscribe_agent_events(&id, "main")
            .await
            .expect("main events");
        let mut metadata = mgr.subscribe_session_metadata(&id).await.expect("metadata");
        let epoch = mgr.get_event_sender(&id).unwrap().epoch().to_string();
        mgr.get_event_sender(&id)
            .unwrap()
            .send(crate::agent::events::AgentUpdate::TextDelta {
                text: "卸载前".into(),
            });
        assert_eq!(events.recv().await.expect("event channel open").seq, 1);

        assert!(mgr.unload_session(&id).await);
        assert!(mgr.get_session(&id).is_none(), "会话表不再持有它的 runtime");

        assert!(mgr.load_session(&id).await);
        let stream = mgr.get_event_sender(&id).unwrap();
        assert_eq!(stream.epoch(), epoch, "重建认领停泊的通道：纪元不变");
        assert_eq!(stream.last_seq(), 1, "序号从停泊时接着走");
        assert!(
            metadata.try_recv().is_ok(),
            "会话回到内存：推一次全量名册，让还挂着的订阅者对齐"
        );

        stream.send(crate::agent::events::AgentUpdate::TextDelta {
            text: "卸载后".into(),
        });
        let after = events.recv().await.expect("卸载前挂上的接收端仍然收得到");
        assert_eq!((after.epoch.as_str(), after.seq), (epoch.as_str(), 2));
        let replayed = mgr
            .replay_agent_events(&id, "main", &epoch, 0)
            .await
            .expect("同一个纪元，卸载前的那一条补得回来");
        assert_eq!(
            replayed.iter().map(|event| event.seq).collect::<Vec<_>>(),
            [1, 2]
        );
    }

    /// 闲置回收的闸门：有 Run 在跑的、闲置未满的、还等着定时提醒的都不卸；
    /// 三样都不占的才换出内存
    #[tokio::test]
    async fn idle_unload_takes_only_sessions_that_are_idle_and_free() {
        use crate::agent::runtime::AgentRunState;
        use crate::agent::sessions::notice_bus::Notice;
        use std::time::Duration;

        let mgr = registry_with_db();
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        let runtime = mgr.get_session(&id).unwrap().runtime();
        let idle = Duration::ZERO;

        runtime.lock().await.set_state(AgentRunState::Running);
        assert_eq!(mgr.unload_idle_sessions(idle).await, 0, "有 Run 在跑");

        runtime.lock().await.set_state(AgentRunState::Idle);
        assert_eq!(
            mgr.unload_idle_sessions(Duration::from_secs(3600)).await,
            0,
            "闲置未满"
        );
        assert!(mgr.get_session(&id).is_some());

        let session = mgr.get_session(&id).unwrap();
        session.inbox.notify_after(
            Duration::from_secs(3600),
            Notice::timer(None, "回来看构建".into()),
            session.session_cancel.clone(),
        );
        assert_eq!(mgr.unload_idle_sessions(idle).await, 0, "有提醒还没到点");
        assert!(
            !mgr.unload_session(&id).await,
            "显式卸载同样不放行：换了内存，这个提醒就没了"
        );

        // 测试里直接撤销提醒（正式路径是到点投递或销毁），等它退出登记
        session.session_cancel.cancel();
        for _ in 0..100 {
            if !session.inbox.has_pending_notices() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(mgr.unload_idle_sessions(idle).await, 1);
        assert!(mgr.get_session(&id).is_none());
    }

    /// 停泊表有上限：满了之后闲置的会话照常驻留，不挤掉别人的通道——
    /// 被挤掉的订阅者会静默失联
    #[tokio::test]
    async fn a_full_parking_table_stops_unloading_instead_of_evicting_subscribers() {
        use std::time::Duration;

        let mgr = registry_with_db();
        let mut watchers = Vec::new();
        let mut ids = Vec::new();
        for _ in 0..=PARKED_CHANNELS_LIMIT {
            let id = mgr
                .create_session(AgentConfig::default())
                .expect("create session");
            watchers.push(mgr.subscribe_session_metadata(&id).await.expect("metadata"));
            ids.push(id);
        }

        assert_eq!(
            mgr.unload_idle_sessions(Duration::ZERO).await,
            PARKED_CHANNELS_LIMIT
        );
        let resident: Vec<&String> = ids
            .iter()
            .filter(|id| mgr.get_session(id).is_some())
            .collect();
        assert_eq!(resident.len(), 1, "超出上限的那一个留在内存里");
        assert_eq!(mgr.parked.len(), PARKED_CHANNELS_LIMIT);
        assert!(
            mgr.parked.iter().all(|entry| entry.has_subscribers()),
            "先到的订阅者一个都没被挤掉"
        );
    }

    /// 销毁一个已卸载的会话：停泊的通道一并撤掉，订阅者收到的是通道关闭
    #[tokio::test]
    async fn destroying_an_unloaded_session_closes_its_parked_channels() {
        let mgr = registry_with_db();
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        let mut events = mgr
            .subscribe_agent_events(&id, "main")
            .await
            .expect("main events");
        assert!(mgr.unload_session(&id).await);
        assert!(mgr.parked.contains_key(&id));

        assert!(mgr.destroy_session(&id).await);
        assert!(mgr.parked.is_empty());
        assert!(matches!(
            events.recv().await,
            Err(tokio::sync::broadcast::error::RecvError::Closed)
        ));
    }

    /// 停泊只为还挂着的订阅者存在：最后一个接收端没了，下一轮回收就把通道清掉；
    /// 之后再装载就当第一次建（新的纪元），不报错
    #[tokio::test]
    async fn parked_channels_are_reclaimed_once_nobody_is_watching() {
        use std::time::Duration;

        let mgr = registry_with_db();
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        let events = mgr
            .subscribe_agent_events(&id, "main")
            .await
            .expect("main events");
        let epoch = mgr.get_event_sender(&id).unwrap().epoch().to_string();
        assert!(mgr.unload_session(&id).await);

        assert_eq!(mgr.unload_idle_sessions(Duration::ZERO).await, 0);
        assert!(mgr.parked.contains_key(&id), "还有订阅者：留着");

        drop(events);
        assert_eq!(mgr.unload_idle_sessions(Duration::ZERO).await, 0);
        assert!(!mgr.parked.contains_key(&id), "没人看了：回收");

        assert!(mgr.load_session(&id).await);
        assert_ne!(
            mgr.get_event_sender(&id).unwrap().epoch(),
            epoch,
            "停泊流没了就新建：认领是幂等的"
        );
    }
}
