//! 工具域测试共用设施（仅测试编译）
//!
//! 最小 ToolContext 的构造只此一份——各工具测试不必各自复制，
//! 复制出来的会随 ToolContext 字段演进各自腐烂。

use std::sync::Arc;

use crate::provider::{
    GenerationEvent, GenerationEventStream, GenerationStream, Provider, ProviderError, ToolDef,
};
use crate::vocabulary::{ProviderMessage, Usage};
use futures::stream;
use tokio::sync::Mutex;

use crate::agent::context::{ContextManager, ContextTransform};
use crate::agent::runtime::config::AgentConfig;
use crate::agent::tools::context::ToolContext;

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

/// 每份测试现场独一份的作用域 id。后台输出、工具产物、文件追踪都落在 sessions/<id>/
/// 下：固定名字会让并行用例互相删文件——收尾的 remove_dir_all 删掉了别的用例
/// 正在写的后台输出（实拍 shell_exec 的输出用例满载必红）。label 只为人读
pub(crate) fn unique_scope_id(label: &str) -> String {
    format!("{label}-{}", uuid::Uuid::new_v4().simple())
}

// ─── 工具箱 ──────────────────────────────────────────────────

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

// ─── 脚本化假模型 ──────────────────────────────────────────────

/// 按脚本吐流的假模型：一次 stream_generation 弹一份现成的流，脚本耗尽后
/// 安静收尾（模型不再说话、不再调工具）
pub(crate) struct ScriptedProvider {
    streams:
        std::sync::Mutex<std::collections::VecDeque<Result<GenerationEventStream, ProviderError>>>,
}

impl ScriptedProvider {
    pub(crate) fn new(script: Vec<Result<GenerationEventStream, ProviderError>>) -> Self {
        Self {
            streams: std::sync::Mutex::new(script.into()),
        }
    }
}

#[async_trait::async_trait]
impl Provider for ScriptedProvider {
    async fn stream_generation(
        &self,
        _system: &str,
        _messages: &[ProviderMessage],
        _tools: &[ToolDef],
    ) -> Result<GenerationStream, ProviderError> {
        self.streams
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pop_front()
            .unwrap_or_else(|| Ok(quiet_stream()))
            .map(GenerationStream::new)
    }

    async fn complete_generation(
        &self,
        _system: &str,
        _messages: &[ProviderMessage],
        _tools: &[ToolDef],
    ) -> Result<String, ProviderError> {
        Err(ProviderError::StreamParse(
            "脚本化假模型不产出摘要".to_string(),
        ))
    }
}

/// 一段思考 + 一段正文 + Done
pub(crate) fn reply_stream(
    thinking: &str,
    text: &str,
) -> Result<GenerationEventStream, ProviderError> {
    Ok(Box::pin(stream::iter(vec![
        Ok(GenerationEvent::ThinkingDelta {
            text: thinking.to_string(),
        }),
        Ok(GenerationEvent::TextDelta {
            text: text.to_string(),
        }),
        Ok(done_event()),
    ])))
}

/// 一次工具调用（Begin/Delta/End）+ Done
pub(crate) fn call_stream(
    name: &str,
    args_json: &str,
) -> Result<GenerationEventStream, ProviderError> {
    Ok(Box::pin(stream::iter(vec![
        Ok(GenerationEvent::ToolCallBegin {
            id: "call-1".to_string(),
            name: name.to_string(),
        }),
        Ok(GenerationEvent::ToolCallDelta {
            id: "call-1".to_string(),
            args_json: args_json.to_string(),
        }),
        Ok(GenerationEvent::ToolCallEnd { id: String::new() }),
        Ok(done_event()),
    ])))
}

fn done_event() -> GenerationEvent {
    GenerationEvent::Done {
        usage: Usage {
            input_tokens: 10,
            output_tokens: 5,
            ..Default::default()
        },
    }
}

fn quiet_stream() -> GenerationEventStream {
    Box::pin(stream::iter(vec![Ok(done_event())]))
}

// ─── 不压的压缩替身 ───────────────────────────────────────────

/// 不压：手搭 RuntimeDeps 的用例用它占位——触发点照叫，什么都不做
pub(crate) struct NoCompaction;

#[async_trait::async_trait]
impl ContextTransform for NoCompaction {
    async fn schedule(
        &self,
        _context: &Arc<Mutex<ContextManager>>,
        _run_provider: &Option<Arc<dyn Provider>>,
        _agent_config: &AgentConfig,
    ) {
    }

    async fn take_stalled_notice(&self, _context: &Arc<Mutex<ContextManager>>) -> Option<String> {
        None
    }

    async fn recover_overflow(
        &self,
        _context: &Arc<Mutex<ContextManager>>,
        _provider: &Arc<dyn Provider>,
    ) -> bool {
        false
    }
}

// ─── 平台测试探针 ────────────────────────────────────────────
//
// 内核测试要看「按装配注册后的样子」：名字与别名、能力面（路径/命令事实）、
// 真执行。具体工具在 wem-agent——这里给同形的探针，断言针对平台行为。

/// 一组探针：文件读/写、搜索、shell、时间（名字与别名按装配后的样子）
pub(crate) fn probe_registry() -> crate::agent::tools::ToolRegistry {
    use crate::agent::tool_source::ToolSource;
    let registry = crate::agent::tools::ToolRegistry::new();
    registry.register_fs(ProbeReadFile);
    registry.register_fs(ProbeWriteFile);
    registry.register_in(ToolSource::builtin("search"), Arc::new(ProbeGrep));
    registry.register_shell(ProbeShell);
    registry.register_in(ToolSource::builtin("system"), Arc::new(ProbeTime));
    registry
}

/// 工具面替身：名单 = 注册表全量（平台测试只关心「名单被吸附」这件事）
pub(crate) struct AllToolsSurface;

impl crate::agent::tools::ToolSurface for AllToolsSurface {
    fn names(
        &self,
        _kind: crate::agent::runtime::AgentKind,
        _allowed: &[String],
        registry: &crate::agent::tools::ToolRegistry,
    ) -> Vec<String> {
        registry.all_names()
    }
}

// ─── 文案替身 ────────────────────────────────────────────────
//
// 记录内核交给它的数据、返回可辨认的 token。内核测试守机制（哪段进了 system、
// 丢了哪些数、通知发没发）；措辞的逐字守卫在业务侧（DefaultPrompt 的用例）。
// trait 的方法必须全部实现是语言规定，这里只有被断言到的三处记数据，其余
// 一行 token——不是产品文案的副本

#[derive(Default)]
pub(crate) struct TestPrompt {
    /// 机械折叠交给文案的事实
    folds: std::sync::Mutex<Vec<crate::agent::prompt_text::FoldDigest>>,
    /// 说明书交给文案的条目 (path, truncated)
    folder_docs: std::sync::Mutex<Vec<(Vec<std::path::PathBuf>, bool)>>,
}

impl TestPrompt {
    pub(crate) fn folds(&self) -> Vec<crate::agent::prompt_text::FoldDigest> {
        self.folds.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub(crate) fn folder_docs(&self) -> Vec<(Vec<std::path::PathBuf>, bool)> {
        self.folder_docs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl crate::agent::prompt_text::PromptText for TestPrompt {
    fn main_identity(&self, _: &std::path::Path) -> String {
        "<main-identity>".into()
    }
    fn sub_agent_identity(&self, _: &str, _: &str) -> String {
        "<sub-agent-identity>".into()
    }
    fn copy_identity(&self, _: &str, _: &str) -> String {
        "<copy-identity>".into()
    }
    fn assistant_identity(&self, _: &std::path::Path) -> String {
        "<assistant-identity>".into()
    }
    fn assistant_rules(&self) -> String {
        "<assistant-rules>".into()
    }
    fn rules(&self) -> String {
        "<rules>".into()
    }
    fn sub_agent_rules(&self) -> String {
        "<sub-agent-rules>".into()
    }
    fn safety(&self) -> String {
        "<safety>".into()
    }
    fn tools_section(&self, guides: &[(&str, &str)]) -> String {
        guides
            .iter()
            .map(|(name, _)| format!("<tools:{name}>"))
            .collect()
    }
    fn folder_doc(&self, entries: &[(&std::path::Path, &str)], truncated: bool) -> String {
        self.folder_docs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((
                entries.iter().map(|(path, _)| path.to_path_buf()).collect(),
                truncated,
            ));
        "<folder-doc>".into()
    }
    fn environment_block(&self, _: &crate::agent::context::EnvironmentSnapshot) -> String {
        "<environment>".into()
    }
    fn environment_update(&self, _: &crate::agent::context::EnvironmentSnapshot) -> String {
        "<environment-update>".into()
    }
    fn nudge_stalled(&self) -> String {
        "<nudge-stalled>".into()
    }
    fn tool_calls_incomplete(&self, errors: &str) -> String {
        format!("<tool-calls-incomplete:{errors}>")
    }
    fn cancelled_tool_result(&self) -> String {
        "<cancelled-tool-result>".into()
    }
    fn stop_hook_block(&self, reason: &str) -> String {
        format!("<stop-hook-block:{reason}>")
    }
    fn compact_stalled(&self) -> String {
        "<compact-stalled>".into()
    }
    fn fold_digest(&self, digest: &crate::agent::prompt_text::FoldDigest) -> String {
        self.folds
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(digest.clone());
        // 摘要里带着保留的正文——折叠后的估算要如实反映这一点，否则「正文压不动」
        // 的场景在替身上会被误判成「机械折叠就够小」
        let mut out = String::from("<fold-digest>");
        for (_, text) in &digest.kept {
            out.push_str(text);
        }
        out
    }
    fn repeat_result_stub(&self) -> String {
        "<repeat-result-stub>".into()
    }
    fn lost_result_placeholder(&self, tool_use_id: &str) -> String {
        format!("<lost-result:{tool_use_id}>")
    }
    fn task_interruption(
        &self,
        running: &[crate::agent::prompt_text::TaskLine<'_>],
    ) -> Option<String> {
        (!running.is_empty()).then(|| "<task-interruption>".to_string())
    }
    fn background_progress(&self, _: &str, _: &str) -> String {
        "<background-progress>".into()
    }
    fn background_silent(&self, _: &str, _: &str) -> String {
        "<background-silent>".into()
    }
    fn background_timed_out(&self, summary: &str) -> String {
        format!("<background-timed-out:{summary}>")
    }
    fn no_vision_support(&self) -> String {
        "<no-vision>".into()
    }
    fn summary_request(&self, files: &str) -> String {
        format!("<summary-request:{files}>")
    }
    fn earlier_summary(&self, summary: &str) -> String {
        format!("<earlier-summary:{summary}>")
    }
    fn files_touched_marker(&self) -> &str {
        "<files-touched>"
    }
}

fn probe_path(
    args: &serde_json::Value,
    working_dir: &std::path::Path,
) -> Option<std::path::PathBuf> {
    args.get("path")
        .and_then(|v| v.as_str())
        .map(|path| working_dir.join(path))
}

/// read_file 的规范形状是 files 数组（平台的参数归一按这个名字搬 path）
fn probe_read_paths(
    args: &serde_json::Value,
    working_dir: &std::path::Path,
) -> Vec<std::path::PathBuf> {
    args.get("files")
        .and_then(|v| v.as_array())
        .map(|files| {
            files
                .iter()
                .filter_map(|entry| entry.get("path").and_then(|v| v.as_str()))
                .map(|path| working_dir.join(path))
                .collect()
        })
        .unwrap_or_default()
}

struct ProbeReadFile;

#[async_trait::async_trait]
impl crate::agent::tools::Tool for ProbeReadFile {
    fn name(&self) -> &str {
        "read_file"
    }
    fn description(&self) -> &str {
        "探针：读一个文件"
    }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {"files": {
            "type": "array",
            "items": {"type": "object", "properties": {"path": {"type": "string"}}},
        }}})
    }
    fn aliases(&self) -> &'static [&'static str] {
        &["read"]
    }
    fn summary(&self, _: &serde_json::Value, _: &crate::agent::tools::ToolResult) -> String {
        "read".into()
    }
    async fn execute(
        &self,
        args: serde_json::Value,
        ctx: &ToolContext,
    ) -> crate::agent::tools::ToolResult {
        let Some(path) = probe_read_paths(&args, &ctx.env.working_dir)
            .into_iter()
            .next()
        else {
            return crate::agent::tools::ToolResult::error("缺少 path");
        };
        match tokio::fs::read_to_string(&path).await {
            Ok(text) => crate::agent::tools::ToolResult::ok(text),
            Err(error) => crate::agent::tools::ToolResult::error(format!("读取失败: {error}")),
        }
    }
}

impl crate::agent::tools::FsTool for ProbeReadFile {
    fn path_targets(
        &self,
        args: &serde_json::Value,
        working_dir: &std::path::Path,
    ) -> Vec<std::path::PathBuf> {
        probe_read_paths(args, working_dir)
    }
}

struct ProbeWriteFile;

#[async_trait::async_trait]
impl crate::agent::tools::Tool for ProbeWriteFile {
    fn name(&self) -> &str {
        "write_file"
    }
    fn description(&self) -> &str {
        "探针：写一个文件"
    }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {
            "path": {"type": "string"},
            "content": {"type": "string"},
        }})
    }
    fn summary(&self, _: &serde_json::Value, _: &crate::agent::tools::ToolResult) -> String {
        "write".into()
    }
    async fn execute(
        &self,
        args: serde_json::Value,
        ctx: &ToolContext,
    ) -> crate::agent::tools::ToolResult {
        let Some(path) = probe_path(&args, &ctx.env.working_dir) else {
            return crate::agent::tools::ToolResult::error("缺少 path");
        };
        let content = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
        match tokio::fs::write(&path, content).await {
            Ok(()) => crate::agent::tools::ToolResult::ok("written"),
            Err(error) => crate::agent::tools::ToolResult::error(format!("写入失败: {error}")),
        }
    }
}

impl crate::agent::tools::FsTool for ProbeWriteFile {
    fn path_targets(
        &self,
        args: &serde_json::Value,
        working_dir: &std::path::Path,
    ) -> Vec<std::path::PathBuf> {
        probe_path(args, working_dir).into_iter().collect()
    }
}

struct ProbeGrep;

#[async_trait::async_trait]
impl crate::agent::tools::Tool for ProbeGrep {
    fn name(&self) -> &str {
        "grep"
    }
    fn description(&self) -> &str {
        "探针：搜索"
    }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {"pattern": {"type": "string"}}})
    }
    fn aliases(&self) -> &'static [&'static str] {
        &["rg"]
    }
    fn summary(&self, _: &serde_json::Value, _: &crate::agent::tools::ToolResult) -> String {
        "grep".into()
    }
    async fn execute(
        &self,
        _: serde_json::Value,
        _: &ToolContext,
    ) -> crate::agent::tools::ToolResult {
        crate::agent::tools::ToolResult::ok("")
    }
}

struct ProbeShell;

#[async_trait::async_trait]
impl crate::agent::tools::Tool for ProbeShell {
    fn name(&self) -> &str {
        "shell_exec"
    }
    fn description(&self) -> &str {
        "探针：起一条命令并交回输出"
    }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {
            "command": {"type": "string"},
            "description": {"type": "string"},
        }})
    }
    fn summary(&self, _: &serde_json::Value, result: &crate::agent::tools::ToolResult) -> String {
        result.content.clone()
    }
    async fn execute(
        &self,
        args: serde_json::Value,
        ctx: &ToolContext,
    ) -> crate::agent::tools::ToolResult {
        let command = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
        // 平台进程层（wem-agent 的 shell）不进内核：探针自己起解释器。Windows
        // 走 PowerShell（用例里的命令是 PowerShell 语法），其余走 sh
        let mut cmd = if cfg!(target_os = "windows") {
            let mut c = tokio::process::Command::new("powershell");
            c.args(["-NoProfile", "-NonInteractive", "-Command", command]);
            c
        } else {
            let mut c = tokio::process::Command::new("sh");
            c.arg("-c").arg(command);
            c
        };
        let output = cmd.current_dir(&ctx.env.working_dir).output().await;
        match output {
            Ok(output) => crate::agent::tools::ToolResult::ok(
                String::from_utf8_lossy(&output.stdout).to_string(),
            ),
            Err(error) => crate::agent::tools::ToolResult::error(format!("起进程失败: {error}")),
        }
    }
}

impl crate::agent::tools::ShellTool for ProbeShell {
    fn command_target(&self, args: &serde_json::Value) -> Option<String> {
        args.get("command")
            .and_then(|v| v.as_str())
            .map(str::to_string)
    }
}

struct ProbeTime;

#[async_trait::async_trait]
impl crate::agent::tools::Tool for ProbeTime {
    fn name(&self) -> &str {
        "current_time"
    }
    fn description(&self) -> &str {
        "探针：报当前时间"
    }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {}})
    }
    fn summary(&self, _: &serde_json::Value, _: &crate::agent::tools::ToolResult) -> String {
        "time".into()
    }
    async fn execute(
        &self,
        _: serde_json::Value,
        _: &ToolContext,
    ) -> crate::agent::tools::ToolResult {
        crate::agent::tools::ToolResult::ok("12:00:00")
    }
}

// ─── 存储出口替身 ──────────────────────────────────────────────
//
// 落盘不在内核：测试只关心「引用能取回全文」「存不了时正文留在结果里」，
// 布局归业务实现的测试。产物写进本进程独占的临时目录——目录刻意留到进程
// 退出后不删，理由同 init_test_data_root

/// 写得进去的产物存储：每份一个 uuid 文件，引用带回原文字节数
pub(crate) struct TestArtifactStore;

fn artifact_dir() -> &'static std::path::Path {
    static DIR: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    DIR.get_or_init(|| tempfile::tempdir().expect("系统临时目录不可用"))
        .path()
}

#[async_trait::async_trait]
impl crate::agent::tools::ArtifactStore for TestArtifactStore {
    async fn put_text(
        &self,
        content: &str,
    ) -> Result<crate::vocabulary::ToolArtifactRef, crate::agent::tools::ArtifactError> {
        let path = artifact_dir().join(format!("{}.txt", uuid::Uuid::new_v4()));
        tokio::fs::write(&path, content).await?;
        Ok(crate::vocabulary::ToolArtifactRef {
            path: path.to_string_lossy().into_owned(),
            original_bytes: content.len() as u64,
        })
    }

    async fn put_binary(
        &self,
        bytes: &[u8],
        extension: &str,
    ) -> Result<std::path::PathBuf, crate::agent::tools::ArtifactError> {
        let path = artifact_dir().join(format!("{}.{extension}", uuid::Uuid::new_v4()));
        tokio::fs::write(&path, bytes).await?;
        Ok(path)
    }

    fn is_artifact(&self, path: &std::path::Path) -> bool {
        path.starts_with(artifact_dir())
    }
}

/// 永远存不了：守「落盘失败不把成功的工具调用变成错误」
pub(crate) struct FailingArtifactStore;

#[async_trait::async_trait]
impl crate::agent::tools::ArtifactStore for FailingArtifactStore {
    async fn put_text(
        &self,
        _: &str,
    ) -> Result<crate::vocabulary::ToolArtifactRef, crate::agent::tools::ArtifactError> {
        Err(std::io::Error::other("disk full").into())
    }

    async fn put_binary(
        &self,
        _: &[u8],
        _: &str,
    ) -> Result<std::path::PathBuf, crate::agent::tools::ArtifactError> {
        Err(std::io::Error::other("disk full").into())
    }

    fn is_artifact(&self, _: &std::path::Path) -> bool {
        false
    }
}

/// 编辑快照替身：开得了点、存得了文件，什么都不真做
pub(crate) struct TestEditSnapshots;

impl crate::agent::tools::EditSnapshotStore for TestEditSnapshots {
    fn open_point(&self) -> Option<String> {
        Some("test-point".into())
    }

    fn save_file(&self, _: &str, _: &std::path::Path) -> bool {
        true
    }
}

/// 通知出口替身：记下框架交出的每条事实（哪个作业、哪种状态、什么正文）
#[derive(Clone, Default)]
pub(crate) struct RecordingNotify(
    std::sync::Arc<std::sync::Mutex<Vec<crate::agent::background::BackgroundNotice>>>,
);

impl RecordingNotify {
    pub(crate) fn notices(&self) -> Vec<crate::agent::background::BackgroundNotice> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl crate::agent::background::BackgroundNotify for RecordingNotify {
    fn notify(&self, notice: crate::agent::background::BackgroundNotice) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(notice);
    }
}

/// 环境探针替身：不起进程、不碰文件——仓库根就是目录自己，无 git
#[derive(Clone, Copy, Default)]
pub(crate) struct TestProbe;

impl crate::agent::context::EnvironmentProbe for TestProbe {
    fn repo_root(&self, dir: &std::path::Path) -> std::path::PathBuf {
        dir.to_path_buf()
    }

    fn folder_name(&self, dir: &std::path::Path) -> String {
        dir.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    fn git_status(&self, _: &std::path::Path) -> (Option<String>, u32) {
        (None, 0)
    }
}

// ─── provider 投影用的图片 ──────────────────────────────────

/// 一张 1×1 的 png。投影函数吃真实文件路径，所以测试必须把它落盘。
const ONE_PIXEL_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

/// 在独占的临时目录里写一张 1×1 png，返回目录与图片路径。
///
/// 调用方必须把目录绑到变量上并活到测试结尾，否则图片会在投影读取之前被删掉。
/// 用独占目录而不是固定文件名：并行跑测试时固定名字会互相覆盖，还留下永不清理的垃圾。
pub(crate) fn write_test_png(name: &str) -> (tempfile::TempDir, String) {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(ONE_PIXEL_PNG)
        // 常量是编译期固定的合法 base64，解码只可能成功
        .expect("ONE_PIXEL_PNG 不是合法 base64");
    let dir = tempfile::tempdir().expect("系统临时目录不可用，投影测试无法落盘");
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).expect("临时目录不可写，投影测试无法落盘");
    let shown = path.to_string_lossy().into_owned();
    (dir, shown)
}
