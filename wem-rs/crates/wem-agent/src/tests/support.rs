//! 工具域测试共用设施（仅测试编译）
//!
//! 最小 ToolContext 的构造只此一份——各工具测试不必各自复制，
//! 复制出来的会随 ToolContext 字段演进各自腐烂。

use std::sync::Arc;

use crate::agent::runtime::ExecutionResources;
use crate::agent::tools::context::{ToolContext, ToolEnv, ToolIdent, ToolResources};

// ─── 数据根隔离 ──────────────────────────────────────────────

/// 本进程的 WEM_DATA_ROOT 与家目录（USERPROFILE / HOME）指到同一个独占临时目录：
/// 测试不再读写真实的开发数据根（exe 往上找 .git 得到的那份 .wem_develop——
/// 开发者的会话、tui-state.json 都在里面），也不在真实家目录里建 ~/.wem。
///
/// 家目录必须一起搬：WEM_DATA_ROOT 管不到它，assistant_working_dir()（全局助手的
/// 工作区）与全局权限配置直接读家目录，漏一个就写进用户家里。
///
/// 触碰数据根之前必须调用：环境变量是进程级的，晚一步就已经写进去了，而
/// 已经建好的目录没法事后收回。目录刻意留到进程退出后不删——Rust 的静态量
/// 在进程退出时不跑析构，能覆盖「整个测试进程生命周期」的只有不删。
pub(crate) fn init_test_data_root() {
    static DATA_ROOT: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    DATA_ROOT.get_or_init(|| {
        // 名字带 wem-test- 前缀：跑完留在系统临时目录里的垃圾一眼能认出来源
        let dir = tempfile::Builder::new()
            .prefix("wem-test-")
            .tempdir()
            .expect("系统临时目录不可用，测试无法隔离数据根");
        // SAFETY: 只在第一次进入时写一次，此后不再修改；进程内并发读安全
        unsafe {
            std::env::set_var("WEM_DATA_ROOT", dir.path());
            // ~ 只认这两个变量（Windows 优先 USERPROFILE），家目录跟着搬
            std::env::set_var("USERPROFILE", dir.path());
            std::env::set_var("HOME", dir.path());
        }
        dir
    });
}

/// 每份测试现场独一份的会话 id。后台输出、工具产物、文件追踪都落在 sessions/<id>/
/// 下：固定名字会让并行用例互相删文件——收尾的 remove_dir_all 删掉了别的用例
/// 正在写的后台输出（实拍 shell_exec 的输出用例满载必红）。label 只为人读
pub(crate) fn unique_session_id(label: &str) -> String {
    format!("{label}-{}", uuid::Uuid::new_v4().simple())
}

// ─── 上下文与工具 ────────────────────────────────────────────

/// 构造最小 ToolContext：独立的任务登记表与文件追踪器；
/// progress 通道丢弃接收端（工具向无人听的通道 emit 是安全空操作）
pub(crate) fn test_ctx(working_dir: &std::path::Path) -> ToolContext {
    test_ctx_with(
        working_dir,
        Arc::new(crate::agent::tools::ToolRegistry::new()),
    )
}

/// 独占工作目录里的上下文：目录随返回值交给调用方，必须绑到变量上活到用例
/// 结尾——工具按它解析相对路径，目录没了断言就落空
pub(crate) fn test_ctx_in_temp_dir() -> (tempfile::TempDir, ToolContext) {
    let dir = tempfile::tempdir().expect("系统临时目录不可用");
    let ctx = test_ctx(dir.path());
    (dir, ctx)
}

/// 指定工具箱的上下文：要断言目录里出现某个来源（今天可选来源只剩 MCP）时用
pub(crate) fn test_ctx_with(
    working_dir: &std::path::Path,
    sources: Arc<crate::agent::tools::ToolRegistry>,
) -> ToolContext {
    // 上下文里挂着落盘的工具产物与会写穿的文件追踪器，两个都落在数据根下
    init_test_data_root();
    let session_id = unique_session_id("test");
    let progress = crate::agent::event_stream::AgentEventStream::new(session_id.clone(), "main");
    let (roster_tx, _) = tokio::sync::broadcast::channel(1);
    let execution = Arc::new(ExecutionResources::for_session(
        None,
        session_id.clone(),
        roster_tx,
    ));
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
            session_id,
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
            background: execution.background.clone(),
            tasks: execution.tasks.clone(),
            file_tracker: execution.file_tracker.clone(),
            // 默认按「放弃」返回；需要断言回答的测试自行替换（见 ask_user 测试）
            ask: Arc::new(NoAnswer),
            // 默认不落快照（测试不触碰真实数据目录）
            snapshot: Arc::new(|_| {}),
        },
        progress,
        // 单元测试直接驱动工具本体（不经执行门），凭据走过测试专用通道
        clearance: crate::agent::permission::Clearance::for_test(),
    }
}

/// 装一个假的 MCP 来源（一个 operation）。可选来源的用例靠它：内核自带的
/// 来源全是核心能力，可选来源只剩 MCP 这一种，没有内置的可选来源可借。
pub(crate) fn install_optional_source(
    reg: &crate::agent::tools::registry::ToolRegistry,
    server: &str,
    operation: &str,
) {
    struct Probe(String);

    #[async_trait::async_trait]
    impl crate::agent::tools::interface::Tool for Probe {
        fn name(&self) -> &str {
            &self.0
        }
        fn description(&self) -> &str {
            "probe operation of a fake optional source"
        }
        fn input_schema(&self) -> serde_json::Value {
            serde_json::json!({})
        }
        fn summary(
            &self,
            _: &serde_json::Value,
            _: &crate::agent::tools::result::ToolResult,
        ) -> String {
            "probe".into()
        }
        async fn execute(
            &self,
            _: serde_json::Value,
            _: &ToolContext,
        ) -> crate::agent::tools::result::ToolResult {
            crate::agent::tools::result::ToolResult::ok("ok")
        }
    }

    reg.replace_mcp_tools(
        server,
        vec![Arc::new(Probe(operation.to_string()))],
        vec![None],
    )
    // 名字由调用方给、注册表里不会撞上别的来源的名字，注册不会失败
    .expect("fake MCP source registers");
}

struct EmptyHistory;

impl crate::agent::tools::context::HistoryQuerySource for EmptyHistory {
    fn search(
        &self,
        _query: crate::agent::tools::context::HistoryQuery,
    ) -> Result<Vec<crate::agent::tools::context::HistorySearchHit>, String> {
        Ok(Vec::new())
    }
}

/// 测试用 AskSink：恒返回「放弃」回执
struct NoAnswer;

#[async_trait::async_trait]
impl crate::agent::tools::context::AskSink for NoAnswer {
    async fn ask(
        &self,
        _questions: Vec<crate::agent::question::Question>,
        _auto_resolution_ms: Option<u64>,
    ) -> crate::agent::question::QuestionReply {
        crate::agent::question::QuestionReply {
            answers: Vec::new(),
            resolution: crate::agent::question::QuestionResolution::Dismissed,
        }
    }
}
