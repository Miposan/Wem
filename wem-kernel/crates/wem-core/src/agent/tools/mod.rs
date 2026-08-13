//! Tools — Agent 能力层
//!
//! 定义 Tool trait 和 ToolRegistry 工具注册表。
//! 设计基线见 `Note/wem工具系统设计-2026-06-14.md`。
//!
//! ## Tool trait 设计要点
//!
//! - **元数据**：name / description / input_schema / prompt / category
//!   （category 供权限分组 / 子agent工具白名单 / 未来 ToolSearch 共用）
//! - **行为判定（按输入）**：is_read_only / is_destructive / is_concurrency_safe
//!   —— 并发分批（只读批并发、写串行）与权限细化（acceptEdits）的地基
//! - **校验独立**：validate_input（权限之前，失败回灌模型修正）
//! - **结果大小**：max_result_chars（超限由执行层落盘/截断，替代 context.rs 事后截断）
//! - **权限钩子**：path_target / command_target / check_permissions（默认 passthrough）
//! - **执行**：execute(args, ctx) -> ToolResult
//!
//! ## 权限钩子与 permission 模块的解耦
//!
//! permission 模块不依赖 Tool（避免循环依赖）。loop_runner 从 Tool 提取信息构造
//! `ToolCall` 后传入 `PermissionEngine::check`。tools 反向依赖 permission 的 Decision。

pub mod exec_ops;
pub mod file_tracker;
pub mod apply_patch;
pub mod file_ops;
pub mod shell_ops;
pub mod search_ops;
pub mod context_tool;
pub mod current_time;
pub mod knowledge_ops;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::agent::exec::ExecManager;
use crate::agent::permission::Decision;
use crate::agent::provider::ToolDef;

/// 工具执行结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    pub content: String,     // 结果文本或错误信息
    pub is_error: bool,      // true 表示执行出错
}

impl ToolResult {
    pub fn ok(content: impl Into<String>) -> Self {
        Self { content: content.into(), is_error: false }
    }

    pub fn error(content: impl Into<String>) -> Self {
        Self { content: content.into(), is_error: true }
    }
}

/// 工具执行的上下文，每次调用时由 AgentLoop 传入。
/// cancel / progress 让长任务工具（Glob/Grep/长 shell）能响应取消、广播进度。
/// exec 是持久进程管理器（exec_command / write_stdin 跨调用存活的进程注册表）。
pub struct ToolContext {
    pub working_dir: PathBuf,   // 当前工作目录（文件操作的基础路径）
    pub session_id: String,     // 当前会话 ID
    pub cancel: tokio_util::sync::CancellationToken, // 取消令牌（长任务工具可检查响应中断）
    pub progress: tokio::sync::broadcast::Sender<crate::agent::session::AgentEvent>, // 事件广播（工具可发进度）
    pub exec: Arc<ExecManager>, // 持久进程管理器（任务环境化）
    pub file_tracker: Arc<file_tracker::FileReadTracker>, // 文件修改检测（先读后写）
    /// 当前会话上下文用量（token）——AgentLoop 每轮更新，`get_context_remaining` 等工具用
    pub context_used: u32,
    /// 上下文窗口上限（token）
    pub context_max: u32,
    /// 知识库存储（knowledge_ops 工具用；daemon 注入，None = 未注入，工具报错）
    pub store: Option<Arc<crate::knowledge::storage::SqliteStore>>,
}

// ─── 工具分类 ──────────────────────────────────────────────────

/// 工具分类 —— 权限分组 / 子agent工具白名单 / 未来 ToolSearch 延迟加载的共用基础。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolCategory {
    Filesystem,    // file_read/write/edit, glob, grep
    Shell,         // shell_exec
    Knowledge,     // doc_*, memory_*
    Web,           // web_fetch, web_search（未来）
    AgentControl,  // task（子agent，未来）
    Mcp,           // mcp__*
}

impl ToolCategory {
    /// 该分类工具默认是否只读。混合类（Filesystem/Shell/Knowledge）由工具
    /// 自己 is_read_only 按输入细化；纯读类（Web）默认只读。
    pub fn default_read_only(self) -> bool {
        matches!(self, ToolCategory::Web)
    }
}

// ─── schema 生成 helper ────────────────────────────────────────

/// 从 `#[derive(JsonSchema)]` 的 Args struct 自动生成 input_schema（JSON Schema）。
/// 取 schema 主体（type/properties/required），丢弃 schemars 的 $schema/title 外壳。
/// 注：含嵌套 $ref 的复杂类型需 definitions，工具 Args 均为扁平 struct，无此问题。
pub fn schema_for<T: schemars::JsonSchema>() -> serde_json::Value {
    // 注：`gen` 是 edition 2024 保留字，路径段用 r#gen 转义
    let generator = schemars::r#gen::SchemaGenerator::default();
    let root = generator.into_root_schema_for::<T>();
    serde_json::to_value(&root.schema).unwrap_or_else(|_| serde_json::json!({"type": "object"}))
}

// ─── Tool trait ────────────────────────────────────────────────

/// 工具 trait — 所有 Agent 工具必须实现此接口
///
/// 行为判定方法（is_read_only / is_destructive / is_concurrency_safe）与校验
/// （validate_input）均带默认实现。多数工具只需 override `category`，
/// 并在「只读工具」上 override `is_read_only = true`。
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;                          // 工具名称（LLM 调用时使用）
    fn description(&self) -> &str;                   // 工具描述（LLM 选择工具时参考）
    fn input_schema(&self) -> serde_json::Value;     // 输入参数的 JSON Schema（推荐用 schema_for）
    fn prompt(&self) -> &str { "" }                  // 使用指南（注入 system prompt）

    /// 工具分类（权限分组 / 子agent白名单 / 未来 ToolSearch 共用）
    fn category(&self) -> ToolCategory;

    // ── 行为判定（按输入）──

    /// 是否只读（不改外部状态）。默认 = 分类默认值，工具按输入 override。
    /// 决定 acceptEdits 是否自动批准，以及并发分批（只读可并行）。
    fn is_read_only(&self, _args: &serde_json::Value) -> bool {
        self.category().default_read_only()
    }
    /// 是否破坏性操作（删/覆盖/发送，不可逆）。默认 false。
    fn is_destructive(&self, _args: &serde_json::Value) -> bool { false }
    /// 是否并发安全（可与同批工具并行执行）。默认 = is_read_only。
    /// 只读但有内部状态/锁的工具（未来）可 override。
    fn is_concurrency_safe(&self, args: &serde_json::Value) -> bool {
        self.is_read_only(args)
    }

    // ── 输入校验（独立阶段，在权限之前；失败由执行层回灌模型修正）──
    fn validate_input(&self, _args: &serde_json::Value) -> Result<(), String> { Ok(()) }

    // ── 结果大小：超限由执行层落盘/截断（替代 context.rs 事后截断）──
    fn max_result_chars(&self) -> usize { 40_000 }

    // ── 权限钩子（默认 passthrough，文件/shell 类按需 override）──

    /// 目标路径（file_read/write/edit 返回）。触发危险路径检查 + 路径规则匹配。
    fn path_target(&self, _args: &serde_json::Value) -> Option<PathBuf> { None }
    /// 目标命令（shell_exec 返回）。触发命令规则匹配（前缀 `:*` 或精确）。
    fn command_target(&self, _args: &serde_json::Value) -> Option<String> { None }
    /// 工具自身的内容级权限检查（如 Bash 命令分类）。
    /// 返回 None = passthrough；返回 Some(Ask/Deny) 穿透 bypass（bypass-immune）。
    fn check_permissions(&self, _args: &serde_json::Value) -> Option<Decision> { None }

    // ── 执行 ──
    async fn execute(
        &self,
        args: serde_json::Value,
        ctx: &ToolContext,
    ) -> ToolResult;
}

// ─── ToolRegistry ──────────────────────────────────────────────

/// 工具注册表。按名称查找；按 allowed_tools 过滤生成 ToolDef / prompt。
/// 持 [`ExecManager`]：exec_command/write_stdin 依赖它跨调用存活进程。
pub struct ToolRegistry {
    tools: HashMap<String, Arc<dyn Tool>>,
    exec: Arc<ExecManager>,
    file_tracker: Arc<file_tracker::FileReadTracker>,
    /// 知识库存储（knowledge_ops 工具用；None = 未注入）
    store: Option<Arc<crate::knowledge::storage::SqliteStore>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        let mut reg = Self {
            tools: HashMap::new(),
            exec: Arc::new(ExecManager::new()),
            file_tracker: Arc::new(file_tracker::FileReadTracker::new()),
            store: None,
        };
        reg.register_filesystem_tools();
        reg.register_search_tools();
        reg.register_shell_tools();
        reg.register_exec_tools();
        reg.register_knowledge_tools();
        reg.register(Arc::new(context_tool::GetContextRemaining));
        reg.register(Arc::new(current_time::CurrentTime));
        reg
    }

    /// 注入知识库存储（daemon 启动时调用；注入后 knowledge_ops 工具可用）。
    pub fn set_store(&mut self, store: Arc<crate::knowledge::storage::SqliteStore>) {
        self.store = Some(store);
    }

    /// 取知识库存储（AgentLoop 注入每个 ToolContext 用）
    pub fn store(&self) -> Option<Arc<crate::knowledge::storage::SqliteStore>> {
        self.store.clone()
    }

    /// 持久进程管理器（AgentLoop 注入每个 ToolContext 用）
    pub fn exec_manager(&self) -> Arc<ExecManager> {
        self.exec.clone()
    }

    /// 文件修改追踪器（AgentLoop 注入每个 ToolContext 用）
    pub fn file_tracker(&self) -> Arc<file_tracker::FileReadTracker> {
        self.file_tracker.clone()
    }

    /// 文件系统工具（file_read/write/edit）
    fn register_filesystem_tools(&mut self) {
        self.register(Arc::new(file_ops::FileRead));
        self.register(Arc::new(file_ops::FileWrite));
        self.register(Arc::new(file_ops::FileEdit));
        self.register(Arc::new(apply_patch::ApplyPatch));
    }

    /// 搜索工具（glob/grep，ripgrep 内核）
    fn register_search_tools(&mut self) {
        self.register(Arc::new(search_ops::Glob));
        self.register(Arc::new(search_ops::Grep));
    }

    /// Shell 工具（shell_exec）
    fn register_shell_tools(&mut self) {
        self.register(Arc::new(shell_ops::ShellExec));
    }

    /// 持久进程工具（exec_command / write_stdin，任务环境化）
    fn register_exec_tools(&mut self) {
        self.register(Arc::new(exec_ops::ExecCommand));
        self.register(Arc::new(exec_ops::WriteStdin));
    }

    /// 知识库工具（doc_*，读写知识库文档块；依赖注入的 store）
    fn register_knowledge_tools(&mut self) {
        self.register(Arc::new(knowledge_ops::DocList));
        self.register(Arc::new(knowledge_ops::DocRead));
        self.register(Arc::new(knowledge_ops::DocAppendBlock));
        self.register(Arc::new(knowledge_ops::DocUpdateBlock));
        self.register(Arc::new(knowledge_ops::DocDeleteBlock));
    }

    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        self.tools.insert(tool.name().to_string(), tool);
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    pub fn tool_defs(&self, allowed: &[String]) -> Vec<ToolDef> {
        self.filtered_tools(allowed)
            .into_iter()
            .map(|(_, tool)| ToolDef {
                name: tool.name().to_string(),
                description: tool.description().to_string(),
                input_schema: tool.input_schema(),
            })
            .collect()
    }

    pub fn tool_prompts(&self, allowed: &[String]) -> Vec<(&str, &str)> {
        self.filtered_tools(allowed)
            .into_iter()
            .map(|(_, tool)| (tool.name(), tool.prompt()))
            .collect()
    }

    fn filtered_tools(&self, allowed: &[String]) -> Vec<(&String, &Arc<dyn Tool>)> {
        let allowed_set: HashSet<&str> = allowed.iter().map(String::as_str).collect();
        let mut entries: Vec<_> = self
            .tools
            .iter()
            .filter(|(name, _)| allowed_set.is_empty() || allowed_set.contains(name.as_str()))
            .collect();
        entries.sort_unstable_by(|(name_a, _), (name_b, _)| name_a.cmp(name_b));
        entries
    }

    pub fn all_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.tools.keys().cloned().collect();
        names.sort_unstable();
        names
    }
}
