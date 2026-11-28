//! 上下文的两项配置：额度（按角色）与策略（压缩阈值、保留长度、分层开关）

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// 主 Agent 与子 Agent 可使用的上下文额度。
///
/// None 或 0 表示采用当前模型声明的上下文窗口；配置值大于模型窗口时，
/// 实际仍按模型窗口执行。两类 Agent 分别计算自己的有效额度。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContextLimits {
    pub main_max_tokens: Option<u32>,
    pub sub_agent_max_tokens: Option<u32>,
}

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
