//! Context 契约 — 上下文策略（ContextManager 的行为参数）
//!
//! 三级配置：wem.json [agent].context_policy（全局默认）<
//! AgentConfig.context_policy（per-agent 覆盖）< 代码默认值（ContextPolicy::default）。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::message::{Message, MessageKind};

/// 当前 Agent ContextWindow 的完整只读快照。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ContextInspection {
    pub session_id: String,
    pub agent_id: String,
    pub messages: Vec<Message>,
    pub stats: ContextMessageStats,
    pub used_tokens: u32,
    pub max_tokens: u32,
    pub compact: CompactStatus,
}

/// 消息列表汇总，字段与 `messages` 使用同一时刻的数据计算。
#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
pub struct ContextMessageStats {
    pub message_count: usize,
    pub by_kind: Vec<(MessageKind, usize)>,
    pub by_sender: Vec<(String, usize)>,
}

/// 默认上下文窗口上限（模型条目未声明 ctx 时的兜底）。窗口是模型属性：
/// 每轮组装前按「模型声明 > 此默认」解析（见 loop_runner），会话不持有窗口
pub const DEFAULT_MAX_CONTEXT_TOKENS: u32 = 200_000;

/// 上下文策略：压缩阈值 / 保留长度 / 记忆检索 / 分层开关。
/// 策略差异是参数级的（不是行为级）——组装流程结构性分叉出现前不抽 trait。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(default)]
pub struct ContextPolicy {
    /// hard 线：同步兜底压缩阈值（占窗口比例，assemble 预判——后台压缩
    /// 未就绪且真超限时就地压，罕见路径）
    pub compact_threshold: f32,
    /// soft 线：后台预备压缩启动阈值。到线即在后台跑摘要，执行不停，
    /// 下一个 step 边界替换（默认 0.75）
    pub compact_soft_threshold: f32,
    /// 摘要专用模型（缺省 None = 会话当前模型；想省钱指一个便宜模型）
    pub compact_model: Option<String>,
    /// 压缩保留尾部消息数（保证当前任务上下文完整）
    pub compact_keep_tail: usize,
    /// 压不动上限：连续 N 次应用压缩后用量仍超 soft 线 → 警告并停止自动触发
    pub compact_max_retries: usize,
    /// 记忆自动检索条数（0 = 关闭；未来功能，组装器记忆层预留位）
    pub memory_auto_retrieve: usize,
    /// 环境层开关（子 agent 精简策略：关闭后不注入环境快照与更新）
    pub include_environment: bool,
}

impl Default for ContextPolicy {
    fn default() -> Self {
        Self {
            compact_threshold: 0.85,
            compact_soft_threshold: 0.75,
            compact_model: None,
            compact_keep_tail: 4,
            compact_max_retries: 2,
            memory_auto_retrieve: 0,
            include_environment: true,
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
