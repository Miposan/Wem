//! SessionDeps — daemon 注入给 Session 的共享依赖
//!
//! SessionRegistry 装配：create/load 会话时一次性注入 Session，之后 Session
//! 独立编排（起 loop / 子 agent 池 / 压缩 / 落盘），不再回调 SessionRegistry。
//! 热重载经共享句柄生效：models/hooks 是 Arc（替换内容），池参数是
//! Arc<RwLock>（改值）——Session 读到的永远是当前配置。
//!
//! 持久化两条路：主会话流（首条用户消息触发物化，配置从会话创建时的快照读
//! ——append 回调是 sync 的，不能碰 tokio Mutex）与子 agent 流（裸 append，
//! 键 = agent_id，不进 sessions 索引表）。

use std::sync::{Arc, RwLock};
use tokio_util::sync::CancellationToken;

use crate::agent::context::{ContextCompactor, ContextLimits, ContextPolicy, ContextProjector};

use crate::agent::hook::HookEngine;
use crate::agent::ledger::{InputPersistFn, PersistFn};
use crate::agent::prompt_text::PromptText;
use crate::agent::runtime::RuntimeDeps;
use crate::agent::runtime::resources::ExecutionResources;
use crate::agent::tool_stats::AgentStats;
use crate::agent::tools::{
    EventSink, HistoryQuery, HistoryQuerySource, HistoryRecord as ToolHistoryRecord,
    HistorySearchHit as ToolHistorySearchHit, ToolRegistry,
};
use crate::repo::Db;
use wem_agent_core::model::ModelRegistry;

use super::agent_message_log::{AgentMessageLog, MessageRecord, MessageSearchHit};
use crate::agent::ledger::InputCommand;

struct SessionHistoryQuery {
    db: Option<Db>,
}

impl HistoryQuerySource for SessionHistoryQuery {
    fn search(&self, query: HistoryQuery) -> Result<Vec<ToolHistorySearchHit>, String> {
        let log_key = if query.agent_id == crate::agent::sessions::MAIN_AGENT_ID {
            crate::repo::agent_repo::main_agent_key(&query.scope_id)
        } else {
            query.agent_id
        };
        let hits = AgentMessageLog::new(log_key, self.db.clone()).search_archive(
            &query.query,
            query.limit,
            query.context,
        )?;
        Ok(hits.into_iter().map(to_tool_hit).collect())
    }
}

fn to_tool_hit(hit: MessageSearchHit) -> ToolHistorySearchHit {
    ToolHistorySearchHit {
        hit: to_tool_record(hit.hit),
        before: hit.before.into_iter().map(to_tool_record).collect(),
        after: hit.after.into_iter().map(to_tool_record).collect(),
    }
}

fn to_tool_record(record: MessageRecord) -> ToolHistoryRecord {
    ToolHistoryRecord {
        seq: record.seq,
        created_at_ms: record.created_at_ms,
        message: record.message,
    }
}

/// 会话依赖：持久化、模型、工具目录、hooks、统计、池参数和事件汇聚
#[derive(Clone)]
pub struct SessionDeps {
    /// 持久化句柄（事件写入唯一路径；None = 纯内存场景，事件丢弃）
    pub db: Option<Db>,
    /// 模型路由（热重载原地换内容）
    pub models: Arc<RwLock<ModelRegistry>>,
    pub tools: Arc<ToolRegistry>,
    /// 生命周期 hooks（热重载原地换内容）
    pub hooks: Arc<RwLock<HookEngine>>,
    /// 全局统计（跨会话累计）
    pub stats: Arc<AgentStats>,
    /// 上下文策略全局默认（AgentConfig.context_policy 按 agent 覆盖）
    pub global_policy: ContextPolicy,
    /// 主/子 Agent 的上下文额度（热重载共享）
    pub context_limits: Arc<RwLock<ContextLimits>>,
    /// 子 agent 池上限（热重载共享）
    pub max_sub_agents: Arc<RwLock<usize>>,
    /// 空闲多久释放内存（秒；热重载共享）：子 agent 空闲休眠与会话闲置卸载共用
    pub idle_timeout_secs: Arc<RwLock<u64>>,
    /// 模型可见文案的出口：会话装配时确定一次，RuntimeDeps 与 ExecutionResources
    /// 都拿这一份的克隆（内核里 RuntimeDeps.prompt 是唯一的家；档换文案只换这里）
    pub prompt: Arc<dyn PromptText>,
    /// 环境探针：环境块与文件夹说明书的事实从哪来（本机找 .git、跑 git、带缓存）
    pub probe: Arc<dyn wem_agent_core::agent::context::EnvironmentProbe>,
}

impl SessionDeps {
    /// 会话级执行资源：任务登记、后台执行与文件追踪一次建齐，返回登记表与
    /// 执行器供 Session 自己用（内核的 ExecutionResources 只拿钩子与能力包）
    pub(crate) fn session_execution(
        &self,
        session_id: String,
        change_tx: tokio::sync::broadcast::Sender<String>,
    ) -> (
        Arc<ExecutionResources>,
        Arc<wem_agent_core::agent::background::BackgroundRegistry>,
        Arc<crate::agent::process::ProcessExecutor>,
        Arc<crate::agent::sessions::notice_bus::NoticeBus>,
    ) {
        // 名册变化推给客户端：变化回调只报「变了」，不带内容
        let change_scope = session_id.clone();
        let on_change: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let _ = change_tx.send(change_scope.clone());
        });
        let inbox = Arc::new(crate::agent::sessions::notice_bus::NoticeBus::new(
            session_id.clone(),
        ));
        let tasks = Arc::new(wem_agent_core::agent::background::BackgroundRegistry::new(
            on_change,
            inbox.clone(),
            self.prompt.clone(),
        ));
        // 持久登记：有库才落（测试态内存自足）
        let ledger: Option<Arc<dyn wem_agent_core::agent::background::BackgroundLedger>> =
            self.db.clone().map(|db| {
                Arc::new(crate::agent::tasks::TaskLedger::new(db, session_id.clone()))
                    as Arc<dyn wem_agent_core::agent::background::BackgroundLedger>
            });
        let background = Arc::new(crate::agent::process::ProcessExecutor::new(
            session_id,
            tasks.clone(),
            ledger,
        ));
        // 持久化：daemon 重启（客户端全断 10 秒退休）后，agent 对「读过/写过
        // 哪些文件」的记忆不清零——重启后继续打补丁不需要从头重读每个文件
        //（file_tracker.rs 的 persist 注释）
        let execution = Arc::new(ExecutionResources::new(
            Arc::new(
                crate::agent::tools::file_tracker::FileReadTracker::persistent(Arc::new(
                    crate::agent::sessions::fingerprint_store::FileFingerprintStore::at_data_root(),
                )),
            ),
            tasks.clone(),
            Arc::new(crate::agent::tools::ToolCapabilities {
                background: background.clone(),
                tasks: tasks.clone(),
                inbox: inbox.clone(),
            }),
        ));
        (execution, tasks, background, inbox)
    }

    /// 取一份子 Agent 的消息历史。
    /// 追加、重放、删除都归 AgentMessageLog；无 DB 时写入丢弃、读取返回空
    pub(crate) fn agent_message_log(
        &self,
        agent_id: &str,
    ) -> super::agent_message_log::AgentMessageLog {
        super::agent_message_log::AgentMessageLog::new(agent_id.to_string(), self.db.clone())
    }

    pub(crate) fn main_agent_message_log(
        &self,
        agent_id: &str,
        session_id: &str,
    ) -> super::agent_message_log::AgentMessageLog {
        super::agent_message_log::AgentMessageLog::main(
            agent_id.to_string(),
            session_id.to_string(),
            self.db.clone(),
        )
    }

    pub(crate) fn main_persist_fn(&self, main_agent_id: String, session_id: String) -> PersistFn {
        let stream = self.main_agent_message_log(&main_agent_id, &session_id);
        Arc::new(move |write| stream.write(&write).map(|_| ()))
    }

    /// 子 agent 流的 persist：裸追加（键 = agent_id 固化进闭包；
    /// 不进 sessions 索引表、无物化）
    pub(crate) fn sub_persist_fn(&self, agent_id: String) -> PersistFn {
        let stream = self.agent_message_log(&agent_id);
        Arc::new(move |write| stream.write(&write).map(|_| ()))
    }

    pub(crate) fn main_input_persist_fn(
        &self,
        main_agent_id: String,
        session_id: String,
    ) -> InputPersistFn {
        let stream = self.main_agent_message_log(&main_agent_id, &session_id);
        Arc::new(move |command: InputCommand| stream.write_input(&command))
    }

    pub(crate) fn sub_input_persist_fn(&self, agent_id: String) -> InputPersistFn {
        let stream = self.agent_message_log(&agent_id);
        Arc::new(move |command: InputCommand| stream.write_input(&command))
    }

    fn history_query_source(&self) -> Arc<dyn HistoryQuerySource> {
        Arc::new(SessionHistoryQuery {
            db: self.db.clone(),
        })
    }

    /// 从执行上下文构造 runtime 依赖。主/子共用模型、工具、执行服务、hooks
    /// 和统计；事件出口、会话令牌与持久化目标由调用方决定，投影与压缩用引擎
    /// 的默认实现。
    pub(crate) fn runtime_deps(
        &self,
        sink: Arc<dyn EventSink>,
        persist_fn: PersistFn,
        input_persist_fn: InputPersistFn,
        execution: Arc<ExecutionResources>,
        artifacts: Arc<dyn crate::agent::tools::ArtifactStore>,
        edit_snapshots: Arc<dyn crate::agent::tools::EditSnapshotStore>,
        session_cancel: CancellationToken,
    ) -> RuntimeDeps {
        RuntimeDeps {
            models: self.models.clone(),
            tools: self.tools.clone(),
            context_limits: self.context_limits.clone(),
            execution,
            artifact_store: artifacts,
            edit_snapshots,
            hooks: self.hooks.clone(),
            stats: self.stats.clone(),
            sink,
            projector: Arc::new(ContextProjector),
            transform: Arc::new(ContextCompactor::new(
                self.models.clone(),
                persist_fn.clone(),
                session_cancel,
            )),
            surface: Arc::new(crate::agent::sessions::agent_tools::SessionToolSurface),
            prompt: self.prompt.clone(),
            probe: self.probe.clone(),
            sensitive_files: vec![wem_layout::CONFIG_FILE_NAME.to_string()],
            persist_fn,
            input_persist_fn,
            history: self.history_query_source(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::ledger::LedgerMessage;

    #[test]
    fn history_query_resolves_the_log_by_agent_id() {
        let db = crate::repo::init_memory_db();
        AgentMessageLog::new(
            crate::repo::agent_repo::main_agent_key("session-1"),
            Some(db.clone()),
        )
        .append(&LedgerMessage::user("main-only-needle"))
        .unwrap();
        AgentMessageLog::new("agent-sub".into(), Some(db.clone()))
            .append(&LedgerMessage::user("sub-only-needle"))
            .unwrap();
        let source = SessionHistoryQuery { db: Some(db) };

        let main = source
            .search(HistoryQuery {
                scope_id: "session-1".into(),
                agent_id: crate::agent::sessions::MAIN_AGENT_ID.into(),
                query: "main-only-needle".into(),
                limit: 10,
                context: 0,
            })
            .unwrap();
        let sub = source
            .search(HistoryQuery {
                scope_id: "session-1".into(),
                agent_id: "agent-sub".into(),
                query: "sub-only-needle".into(),
                limit: 10,
                context: 0,
            })
            .unwrap();

        assert_eq!(main.len(), 1);
        assert_eq!(sub.len(), 1);
        assert!(
            source
                .search(HistoryQuery {
                    scope_id: "session-1".into(),
                    agent_id: crate::agent::sessions::MAIN_AGENT_ID.into(),
                    query: "sub-only-needle".into(),
                    limit: 10,
                    context: 0,
                })
                .unwrap()
                .is_empty()
        );
    }
}
