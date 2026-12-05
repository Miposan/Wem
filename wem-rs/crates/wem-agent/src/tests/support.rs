//! 会话层测试共用设施（仅测试编译）
//!
//! 工具夹具（最小 ToolContext、假 MCP 来源）随具体工具一起来到会话层；
//! 内核的测试替身（ScriptedProvider、NoCompaction）留在 wem-agent-core。

use std::sync::Arc;

use wem_agent_core::agent::question::{Question, QuestionReply, QuestionResolution};
use wem_agent_core::agent::runtime::ExecutionResources;
use wem_agent_core::agent::tools::{
    AskSink, EventSink, HistoryQuery, HistoryQuerySource, HistorySearchHit, Tool, ToolContext,
    ToolEnv, ToolIdent, ToolRegistry, ToolResources, ToolResult,
};

use wem_agent_core::agent::background::BackgroundRegistry;

use crate::agent::process::ProcessExecutor;
use crate::agent::sessions::notice_bus::NoticeBus;
use crate::agent::tools::ToolCapabilities;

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

/// 会话级执行资源的测试装配：与 SessionDeps::session_execution 同一条路，
/// 只是不落库（纯内存）
pub(crate) fn test_execution(session_id: &str) -> Arc<ExecutionResources> {
    let inbox = Arc::new(NoticeBus::new(session_id.to_string()));
    let tasks = Arc::new(BackgroundRegistry::new(
        Arc::new(|| {}),
        inbox.clone(),
        Arc::new(crate::agent::sessions::prompt_text::DefaultPrompt),
    ));
    let background = Arc::new(ProcessExecutor::new(
        session_id.to_string(),
        tasks.clone(),
        None,
    ));
    let execution = Arc::new(ExecutionResources::new(
        Arc::new(
            wem_agent_core::agent::tools::file_tracker::FileReadTracker::persistent(Arc::new(
                crate::agent::sessions::fingerprint_store::FileFingerprintStore::at_data_root(),
            )),
        ),
        tasks.clone(),
        Arc::new(ToolCapabilities {
            background: background.clone(),
            tasks: tasks.clone(),
            inbox: inbox.clone(),
        }),
    ));
    execution
}

// ─── 上下文与工具 ────────────────────────────────────────────

/// 构造最小 ToolContext：独立的任务登记表与文件追踪器；
/// progress 出口指向无人订阅的事件流（工具回报进度是安全空操作）。
/// 注册表按装配的样子补齐内置工具——内省工具（source_list / source_get）
/// 靠它看到来源
pub(crate) fn test_ctx(working_dir: &std::path::Path) -> ToolContext {
    let sources = Arc::new(ToolRegistry::new());
    crate::agent::tools::builtin::register(&sources);
    test_ctx_with(working_dir, sources)
}

/// 把一份现成的上下文改绑到另一个会话 id：ident 与产物存储一起换，
/// 等价于「用新 id 构造」。只改 ident 不改存储，落盘会进原会话的目录
pub(crate) fn rebind_scope(ctx: &mut ToolContext, session_id: impl Into<String>) {
    let session_id = session_id.into();
    ctx.artifacts =
        Arc::new(crate::agent::sessions::artifact_store::SessionArtifactStore::new(&session_id));
    ctx.ident.scope_id = session_id;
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
    sources: Arc<ToolRegistry>,
) -> ToolContext {
    // 上下文里挂着落盘的工具产物与会写穿的文件追踪器，两个都落在数据根下
    init_test_data_root();
    let session_id = unique_session_id("test");
    let progress: Arc<dyn EventSink> = Arc::new(crate::agent::event_stream::AgentEventStream::new(
        session_id.clone(),
        "main",
    ));
    let execution = test_execution(&session_id);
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
    let artifacts =
        Arc::new(crate::agent::sessions::artifact_store::SessionArtifactStore::new(&session_id));
    ToolContext {
        ident: ToolIdent {
            call_id: "test-call".to_string(),
            scope_id: session_id,
            agent_id: "main".to_string(),
        },
        env: ToolEnv {
            working_dir: working_dir.to_path_buf(),
            cancel: tokio_util::sync::CancellationToken::new(),
            scope_cancel: tokio_util::sync::CancellationToken::new(),
            context_used: 0,
            context_max: 0,
        },
        resources: ToolResources {
            sources,
            history: Arc::new(EmptyHistory),
            visible_sources: Arc::new(visible_sources),
            active_sources: Arc::new(active_sources),
            deferred_sources: Arc::new(Default::default()),
            file_tracker: execution.file_tracker.clone(),
            // 默认按「放弃」返回；需要断言回答的测试自行替换（见 ask_user 测试）
            ask: Arc::new(NoAnswer),
            // 默认不落快照（测试不触碰真实数据目录）
            snapshot: Arc::new(|_| {}),
        },
        capabilities: execution.capabilities.clone(),
        artifacts,
        progress,
        // 单元测试直接驱动工具本体（不经执行门），凭据走过测试专用通道
        clearance: wem_agent_core::agent::permission::Clearance::for_test(),
    }
}

/// 装一个假的 MCP 来源（一个 operation）。可选来源的用例靠它：内核自带的
/// 来源全是核心能力，可选来源只剩 MCP 这一种，没有内置的可选来源可借。
pub(crate) fn install_optional_source(reg: &ToolRegistry, server: &str, operation: &str) {
    struct Probe(String);

    #[async_trait::async_trait]
    impl Tool for Probe {
        fn name(&self) -> &str {
            &self.0
        }
        fn description(&self) -> &str {
            "probe operation of a fake optional source"
        }
        fn input_schema(&self) -> serde_json::Value {
            serde_json::json!({})
        }
        fn summary(&self, _: &serde_json::Value, _: &ToolResult) -> String {
            "probe".into()
        }
        async fn execute(&self, _: serde_json::Value, _: &ToolContext) -> ToolResult {
            ToolResult::ok("ok")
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

// ─── 空替身 ──────────────────────────────────────────────────

struct EmptyHistory;

impl HistoryQuerySource for EmptyHistory {
    fn search(&self, _query: HistoryQuery) -> Result<Vec<HistorySearchHit>, String> {
        Ok(Vec::new())
    }
}

/// 测试用 AskSink：恒返回「放弃」回执
struct NoAnswer;

#[async_trait::async_trait]
impl AskSink for NoAnswer {
    async fn ask(
        &self,
        _questions: Vec<Question>,
        _auto_resolution_ms: Option<u64>,
    ) -> QuestionReply {
        QuestionReply {
            answers: Vec::new(),
            resolution: QuestionResolution::Dismissed,
        }
    }
}
