//! Context 契约 — 上下文策略（ContextManager 的行为参数）
//!
//! 三级配置：wem.json [agent].context_policy（全局默认）<
//! AgentConfig.context_policy（per-agent 覆盖）< 代码默认值（ContextPolicy::default）。
//! 设计见 docs/07-context-manager.md。

use serde::{Deserialize, Serialize};

/// 默认上下文窗口上限（模型条目未声明 ctx 时的兜底）。窗口是模型属性：
/// 每轮组装前按「模型声明 > 此默认」解析（见 loop_runner），会话不持有窗口
pub const DEFAULT_MAX_CONTEXT_TOKENS: u32 = 200_000;

/// 上下文策略：压缩阈值 / 保留长度 / 记忆检索 / 分层开关。
/// 策略差异是参数级的（不是行为级）——组装流程结构性分叉出现前不抽 trait。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ContextPolicy {
    /// 压缩触发阈值（占窗口比例，行动前组装时预判）
    pub compact_threshold: f32,
    /// 压缩保留尾部消息数（保证当前任务上下文完整）
    pub compact_keep_tail: usize,
    /// 记忆自动检索条数（0 = 关闭；未来功能，组装器记忆层预留位）
    pub memory_auto_retrieve: usize,
    /// 环境层开关（子 agent 精简策略：关闭后不注入环境快照与更新）
    pub include_environment: bool,
}

impl Default for ContextPolicy {
    fn default() -> Self {
        Self {
            compact_threshold: 0.85,
            compact_keep_tail: 4,
            memory_auto_retrieve: 0,
            include_environment: true,
        }
    }
}
