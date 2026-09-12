//! SessionEvent — 会话事件类型（事件流本体的载荷模型）
//!
//! 存储层按行存 session_events（session_id + seq + type + actor + data），
//! 本文件定义 Rust 侧的事件枚举与序列化。事件流是唯一真相（append-only），
//! 消息视图由 session_repo::derive_messages 折叠派生。

use serde::{Deserialize, Serialize};

use wem_protocol::message::Message;
use wem_protocol::session::AgentConfig;

/// turn 结束原因（崩溃恢复时合成 interrupted 闭合）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnEndReason {
    /// 正常完成（模型不再调用工具）
    Completed,
    /// 进程中断（崩溃恢复合成 / daemon 被 kill）
    Interrupted,
    /// 用户主动取消（Ctrl+C / abort）
    Aborted,
    /// 执行错误终止（连续失败保护 / provider 不可用等）
    Failed,
}

/// 会话事件（data 列的载荷模型；type/actor 是行级列）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionEvent {
    /// 会话元信息（落盘物化标志：首条用户消息时写）。
    /// 会话定格的全部事实：工作目录 + 主 agent 配置——resume 时一个事件
    /// 读全（执行能力恢复的真相来源）。成员机制的群聊语义已撤：固定
    /// user / main 两个角色，隐含在事件的 actor 约定里，不单独登记
    Meta {
        workspace: Option<String>,
        #[serde(default)]
        main_agent: AgentConfig,
    },
    /// 一次执行开始（actor 列标明执行者）
    TurnStart,
    /// 一次执行结束
    TurnEnd {
        reason: TurnEndReason,
    },
    /// 对话消息（user / assistant；tool_use/tool_result 在 Message 内容块里）。
    /// actor 列区分发言人（"user" 或 agent_id）。
    Message {
        message: Message,
    },
    /// 压缩投影标记：此前（该 agent 视角的）全部消息被摘要遮蔽。
    /// 不改写历史——原始事件永在盘上，派生时跳过被遮蔽段。
    /// 只落在 tool_use↔tool_result 配对完整边界。
    CompactBoundary {
        /// 视角 agent（None = 会话级通用视角；多 agent 各自压缩用）
        agent_id: Option<String>,
        /// 摘要消息（派生时作为历史头部插入）
        summary: Message,
    },
}

impl SessionEvent {
    /// 事件类型标识（存 type 列；Self::type_name 的逆）
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Meta { .. } => "session_meta",
            Self::TurnStart => "turn_start",
            Self::TurnEnd { .. } => "turn_end",
            Self::Message { .. } => "message",
            Self::CompactBoundary { .. } => "compact_boundary",
        }
    }

    /// 是否为消息事件（计数 / title 派生用）
    pub fn is_message(&self) -> bool {
        matches!(self, Self::Message { .. })
    }
}
