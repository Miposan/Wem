//! 工具域测试共用设施（仅测试编译）
//!
//! 最小 ToolContext 的构造只此一份——各工具测试不必各自复制，
//! 复制出来的会随 ToolContext 字段演进各自腐烂。

use std::sync::Arc;

use super::context::{ToolContext, ToolEnv, ToolIdent, ToolResources};
use crate::agent::runtime::ExecutionResources;

/// 构造最小 ToolContext：独立的任务登记表与文件追踪器；
/// progress 通道丢弃接收端（工具向无人听的通道 emit 是安全空操作）
pub(crate) fn test_ctx(working_dir: &std::path::Path) -> ToolContext {
    let progress = crate::agent::event_stream::AgentEventStream::new("test", "main");
    let (roster_tx, _) = tokio::sync::broadcast::channel(1);
    let execution = Arc::new(ExecutionResources::for_session(
        None,
        "test".into(),
        roster_tx,
    ));
    let sources = Arc::new(crate::agent::tools::ToolRegistry::new());
    let visible_sources: std::collections::HashSet<String> = sources
        .source_ids()
        .into_iter()
        .map(|id| id.as_str().to_string())
        .collect();
    let active_sources = visible_sources
        .iter()
        .filter(|source| crate::agent::tools::is_core_source(source))
        .cloned()
        .collect();
    ToolContext {
        ident: ToolIdent {
            call_id: "test-call".to_string(),
            session_id: "test".to_string(),
            agent_id: "main".to_string(),
        },
        env: ToolEnv {
            working_dir: working_dir.to_path_buf(),
            cancel: tokio_util::sync::CancellationToken::new(),
            session_cancel: tokio_util::sync::CancellationToken::new(),
            context_used: 0,
            context_max: 0,
        },
        resources: ToolResources {
            sources,
            history: Arc::new(EmptyHistory),
            visible_sources: Arc::new(visible_sources),
            active_sources: Arc::new(active_sources),
            deferred_sources: Arc::new(Default::default()),
            plugin_host: Arc::new(crate::agent::plugins::PluginHost::new()),
            background: execution.background.clone(),
            tasks: execution.tasks.clone(),
            file_tracker: execution.file_tracker.clone(),
            // 默认按「放弃」返回；需要断言回答的测试自行替换（见 ask_user 测试）
            ask: Arc::new(NoAnswer),
            // 默认不落快照（测试不触碰真实数据目录）
            snapshot: Arc::new(|_| {}),
        },
        progress,
    }
}

struct EmptyHistory;

impl super::context::HistoryQuerySource for EmptyHistory {
    fn search(
        &self,
        _query: super::context::HistoryQuery,
    ) -> Result<Vec<super::context::HistorySearchHit>, String> {
        Ok(Vec::new())
    }
}

/// 测试用 AskSink：恒返回「放弃」回执
struct NoAnswer;

#[async_trait::async_trait]
impl super::context::AskSink for NoAnswer {
    async fn ask(
        &self,
        _questions: Vec<wem_protocol::agent::event::UserQuestion>,
        _auto_resolution_ms: Option<u64>,
    ) -> wem_protocol::agent::event::QuestionReply {
        wem_protocol::agent::event::QuestionReply {
            answers: Vec::new(),
            resolution: wem_protocol::agent::event::QuestionResolution::Dismissed,
        }
    }
}
