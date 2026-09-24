//! ExecContext — 会话执行上下文（Session 自足所需的全部外部资源）
//!
//! SessionManager 装配：create/load 会话时一次性注入 Session，之后 Session
//! 独立编排（起 loop / 子 agent 池 / 压缩 / 落盘），不再回调 SessionManager。
//! 热重载经共享句柄生效：registry/hooks 是 Arc（替换内容），池参数是
//! Arc<RwLock>（改值）——Session 读到的永远是当前配置。
//!
//! 持久化两条路：主会话流（首条用户消息触发物化，配置从会话创建时的快照读
//! ——append 回调是 sync 的，不能碰 tokio Mutex）与子 agent 流（裸 append，
//! 键 = agent_id，不进 sessions 索引表）。

use std::sync::{Arc, RwLock};

use tokio::sync::broadcast;

use wem_protocol::context::ContextPolicy;
use wem_protocol::event::AgentEvent;
use wem_protocol::message::Role;
use wem_protocol::session::AgentConfig;

use crate::agent::hooks::HookEngine;
use crate::agent::provider::ModelRegistry;
use crate::agent::runtime::loop_runner::PersistFn;
use crate::agent::runtime::RuntimeDeps;
use crate::agent::stats::AgentStats;
use crate::agent::tools::agent_ops::AgentControl;
use crate::agent::tools::ToolRegistry;
use crate::repo::Db;

use super::events::{SessionEvent, USER_ACTOR};

/// 会话执行上下文：db + 模型路由 + 工具 + hooks + 统计 + 池参数 + 事件汇聚 + 控制面
#[derive(Clone)]
pub struct ExecContext {
    /// 持久化句柄（事件写入唯一路径；None = 纯内存场景，事件丢弃）
    pub db: Option<Db>,
    /// 模型路由（热重载原地换内容）
    pub registry: Arc<RwLock<ModelRegistry>>,
    /// 工具注册表
    pub tools: Arc<ToolRegistry>,
    /// 生命周期 hooks（热重载原地换内容）
    pub hooks: Arc<RwLock<HookEngine>>,
    /// 全局统计（跨会话累计）
    pub stats: Arc<AgentStats>,
    /// 上下文策略全局默认（AgentConfig.context_policy 按 agent 覆盖）
    pub global_policy: ContextPolicy,
    /// 子 agent 池上限（热重载共享）
    pub max_sub_agents: Arc<RwLock<usize>>,
    /// 子 agent 空闲多久自动休眠（秒；热重载共享）
    pub idle_timeout_secs: Arc<RwLock<u64>>,
    /// 全局事件汇聚通道：各 agent 的泵把 per-agent 事件带 session_id + agent_id
    /// 转发进来，daemon 每连接一个转发任务订阅——事件推送与连接解耦
    pub all_events_tx: broadcast::Sender<(String, Option<String>, AgentEvent)>,
    /// 工具回调面（AgentControl；按 session_id 路由到会话，见 control.rs）
    pub control: Arc<dyn AgentControl>,
}

impl ExecContext {
    /// 裸追加事件（子 agent 流用：键 = 流 id，无物化、不进 sessions 索引表）
    pub(crate) fn append_event(&self, key: &str, actor: &str, event: &SessionEvent) {
        let Some(db) = self.db.as_ref() else { return };
        let conn = crate::repo::init::lock_db(db);
        let now = crate::util::now_iso();
        if let Err(e) = crate::repo::session_repo::append(&conn, key, Some(actor), event, &now) {
            tracing::warn!("事件落流失败: {e}");
        }
    }

    /// 主会话流的 persist：落盘键（session_id）与物化快照（workspace + config，
    /// 会话创建时定格）都固化进闭包——append 回调是 sync 的，不能碰 tokio Mutex
    pub(crate) fn main_persist_fn(&self, session_id: String, workspace: Option<String>, config: AgentConfig) -> PersistFn {
        let exec = self.clone();
        Arc::new(move |actor: &str, event: SessionEvent| {
            let is_user_message = matches!(
                (&event, actor),
                (SessionEvent::Message { message, .. }, USER_ACTOR) if message.role == Role::User
            );
            if is_user_message
                && let Some(db) = exec.db.as_ref() {
                    let conn = crate::repo::init::lock_db(db);
                    if !crate::repo::session_repo::exists(&conn, &session_id).unwrap_or(false)
                        && let Err(e) = crate::repo::session_repo::materialize(
                            &conn, &session_id, workspace.as_deref(), &config, &crate::util::now_iso(),
                        ) {
                            tracing::warn!("物化会话失败: {e}");
                            return;
                        }
                }
            exec.append_event(&session_id, actor, &event);
        })
    }

    /// 子 agent 流的 persist：裸 append（键 = agent_id 固化进闭包；
    /// 不进 sessions 索引表、无物化）
    pub(crate) fn sub_persist_fn(&self, agent_id: String) -> PersistFn {
        let exec = self.clone();
        Arc::new(move |actor: &str, event: SessionEvent| {
            exec.append_event(&agent_id, actor, &event);
        })
    }

    /// 起 agent 事件的转发任务：把单个 agent 自己通道里的事件，复制一份
    /// 转发到全局汇聚通道（带 session_id + agent_id）。主 agent 与每个子
    /// agent 各一个；通道随 runtime 销毁关闭，转发任务自行结束
    pub(crate) fn forward_events(
        &self,
        session_id: &str,
        agent_id: Option<String>,
        agent_tx: &broadcast::Sender<AgentEvent>,
    ) {
        let mut rx = agent_tx.subscribe();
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

    /// 从执行上下文构造 runtime 依赖。主/子共用的资源面（registry/tools/hooks/
    /// stats/control）从这里来；差异项（event_tx 指向谁的通道、persist_fn 写哪条流）
    /// 由调用方决定后传入
    pub(crate) fn runtime_deps(
        &self,
        event_tx: broadcast::Sender<AgentEvent>,
        persist_fn: PersistFn,
    ) -> RuntimeDeps {
        RuntimeDeps {
            registry: self.registry.clone(),
            tools: self.tools.clone(),
            hooks: self.hooks.clone(),
            stats: self.stats.clone(),
            event_tx,
            persist_fn,
            control: self.control.clone(),
        }
    }
}
