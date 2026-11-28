//! Context 契约 — 下一次 Step 的观测快照
//!
//! 上下文的两项配置（额度 ContextLimits、策略 ContextPolicy）是配置形状，
//! 在 crate::settings；这里只有出线的观测结果。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::wire::agent::message::{Message, MessageKind};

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
