//! Context 契约 — 上下文策略与下一次 Step 的观测快照
//!
//! 三级配置：wem.json [agent].context_policy（全局默认）<
//! AgentConfig.context_policy（per-agent 覆盖）< 代码默认值（ContextPolicy::default）。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::agent::message::{Message, MessageKind};

/// 主 Agent 与子 Agent 可使用的上下文额度。
///
/// `None` 或 `0` 表示采用当前模型声明的上下文窗口；配置值大于模型窗口时，
/// 实际仍按模型窗口执行。两类 Agent 分别计算自己的有效额度。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContextLimits {
    pub main_max_tokens: Option<u32>,
    pub sub_agent_max_tokens: Option<u32>,
}

/// 当前 Agent 下一次 Step 将使用的完整上下文只读快照。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ContextSnapshot {
    pub session_id: String,
    pub agent_id: String,
    pub model: String,
    pub entries: Vec<ContextEntry>,
    pub stats: ContextEntryStats,
    pub tokens: ContextTokenUsage,
    pub compact: CompactStatus,
    pub last_usage: ContextUsageSample,
    pub recent_usage: Vec<ContextUsageSample>,
}

/// ModelContext 条目的顶层分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ContextType {
    Environment,
    Message,
}

/// 下一次模型输入中的一项，顺序与实际组装顺序一致。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
pub enum ContextEntry {
    System(String),
    ToolSet(ContextToolSet),
    Runtime(ContextRuntime),
    Hook(Message),
    Message(Message),
}

/// 一个 Step 冻结的完整工具声明。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ContextToolSet {
    #[ts(type = "number")]
    pub generation: u64,
    pub tools: Vec<ContextToolDefinition>,
    pub deferred_sources: Vec<String>,
}

/// 当前机器或工作区带来的临时信息。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ContextRuntime {
    /// 首次环境基线投影进 system；后续变化作为 Runtime 项插入当前位置。
    pub initial: bool,
    pub content: String,
}

/// ModelContext 中一项工具声明。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ContextToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
}

/// 完整上下文的 token 组成。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, TS)]
pub struct ContextTokenUsage {
    pub system: u32,
    pub tools: u32,
    pub runtime: u32,
    pub hooks: u32,
    pub messages: u32,
    pub total: u32,
    pub budget: u32,
    pub tools_over_budget: bool,
}

/// 最近一次 Provider usage 与当时上下文组成的观测样本。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ContextUsageSample {
    #[ts(type = "number")]
    pub input_tokens: u32,
    #[ts(type = "number")]
    pub output_tokens: u32,
    #[ts(type = "number")]
    pub cached_input_tokens: u32,
    #[ts(type = "number")]
    pub cache_creation_input_tokens: u32,
    #[ts(type = "number")]
    pub context_used: u32,
    #[ts(type = "number")]
    pub context_budget: u32,
    #[ts(type = "number")]
    pub system_tokens: u32,
    #[ts(type = "number")]
    pub tools_tokens: u32,
    #[ts(type = "number")]
    pub runtime_tokens: u32,
    #[ts(type = "number")]
    pub hooks_tokens: u32,
    #[ts(type = "number")]
    pub messages_tokens: u32,
}

/// ContextEntry 列表汇总。
#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
pub struct ContextEntryStats {
    pub environment_count: usize,
    pub message_count: usize,
    pub message_by_kind: Vec<(MessageKind, usize)>,
    pub message_by_sender: Vec<(String, usize)>,
}

/// 默认上下文预算（模型条目未声明 ctx 时的兜底）。预算属于本次模型路由：
/// 每轮组装前按「模型声明 > 此默认」解析，会话不保存固定预算。
pub const DEFAULT_MAX_CONTEXT_TOKENS: u32 = 200_000;

/// 上下文策略：压缩阈值 / 保留长度 / 记忆检索 / 分层开关。
/// 策略差异是参数级的（不是行为级）——组装流程结构性分叉出现前不抽 trait。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(default)]
pub struct ContextPolicy {
    /// 压缩线：用量达到预算的这个比例就压缩——先机械压缩（瞬时），
    /// 仍超线再在后台起摘要，执行不停，下一个 step 边界接上
    pub compact_threshold: f32,
    /// 摘要专用模型（缺省 None = 会话当前模型；想省钱指一个便宜模型）
    pub compact_model: Option<String>,
    /// 压缩保留尾部消息数（保证当前任务上下文完整）
    pub compact_keep_tail: usize,
    /// 压不动上限：连续 N 次压缩后用量仍超压缩线 → 警告并停止自动压缩
    pub compact_max_retries: usize,
    /// 记忆自动检索条数（0 = 关闭；未来功能，组装器记忆层预留位）
    pub memory_auto_retrieve: usize,
    /// 环境层开关（子 agent 精简策略：关闭后不注入环境快照与更新）
    pub include_environment: bool,
    /// Tool schema 的软预算。核心工具不受它影响；可选来源超限时延迟暴露。
    #[serde(default = "default_tool_schema_budget")]
    #[ts(type = "number")]
    pub tool_schema_budget: u32,
}

fn default_tool_schema_budget() -> u32 {
    16_384
}

impl Default for ContextPolicy {
    fn default() -> Self {
        Self {
            compact_threshold: 0.85,
            compact_model: None,
            compact_keep_tail: 4,
            compact_max_retries: 2,
            memory_auto_retrieve: 0,
            include_environment: true,
            tool_schema_budget: default_tool_schema_budget(),
        }
    }
}

/// 后台压缩的状态（UsageSnapshot 携带 → Usage 事件 → 状态栏轻量标记）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, TS)]
#[serde(rename_all = "snake_case")]
pub enum CompactStatus {
    /// 无压缩活动
    #[default]
    Idle,
    /// 后台摘要请求进行中（执行不停）
    Running,
    /// 摘要完成，等待下一个 step 边界应用
    Pending,
}

/// 前端传递的用户当前状态，注入到 system prompt
#[derive(Debug, Clone, Serialize, Deserialize, Default, TS)]
pub struct UserContext {
    /// IDE 集成上下文（客户端采集的原始终端/编辑器状态文本，进环境层）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ide_context: Option<String>,
}
