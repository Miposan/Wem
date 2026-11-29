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

use wem_protocol::settings::{ContextLimits, ContextPolicy};

use crate::agent::event_stream::AgentEventStream;
use crate::agent::hooks::HookEngine;
use crate::agent::ledger::{InputPersistFn, PersistFn};
use crate::agent::runtime::RuntimeDeps;
use crate::agent::runtime::resources::ExecutionResources;
use crate::agent::stats::AgentStats;
use crate::agent::tools::{
    HistoryQuery, HistoryQuerySource, HistoryRecord as ToolHistoryRecord,
    HistorySearchHit as ToolHistorySearchHit, ToolRegistry,
};
use crate::repo::Db;
use wem_provider::ModelRegistry;

use super::agent_message_log::{AgentMessageLog, MessageRecord, MessageSearchHit};
use crate::agent::ledger::InputCommand;

struct SessionHistoryQuery {
    db: Option<Db>,
}

impl HistoryQuerySource for SessionHistoryQuery {
    fn search(&self, query: HistoryQuery) -> Result<Vec<ToolHistorySearchHit>, String> {
        let log_key = if query.agent_id == wem_protocol::wire::agent::kind::MAIN_AGENT_ID {
            wem_protocol::settings::main_agent_key(&query.session_id)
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
    /// 工具注册表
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
    /// 子 agent 空闲多久自动休眠（秒；热重载共享）
    pub idle_timeout_secs: Arc<RwLock<u64>>,
}

impl SessionDeps {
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
    /// 和统计；事件通道与持久化目标由调用方决定。
    pub(crate) fn runtime_deps(
        &self,
        event_tx: AgentEventStream,
        persist_fn: PersistFn,
        input_persist_fn: InputPersistFn,
        execution: Arc<ExecutionResources>,
    ) -> RuntimeDeps {
        RuntimeDeps {
            models: self.models.clone(),
            tools: self.tools.clone(),
            context_limits: self.context_limits.clone(),
            execution,
            hooks: self.hooks.clone(),
            stats: self.stats.clone(),
            event_tx,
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
            wem_protocol::settings::main_agent_key("session-1"),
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
                session_id: "session-1".into(),
                agent_id: wem_protocol::wire::agent::kind::MAIN_AGENT_ID.into(),
                query: "main-only-needle".into(),
                limit: 10,
                context: 0,
            })
            .unwrap();
        let sub = source
            .search(HistoryQuery {
                session_id: "session-1".into(),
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
                    session_id: "session-1".into(),
                    agent_id: wem_protocol::wire::agent::kind::MAIN_AGENT_ID.into(),
                    query: "sub-only-needle".into(),
                    limit: 10,
                    context: 0,
                })
                .unwrap()
                .is_empty()
        );
    }
}
