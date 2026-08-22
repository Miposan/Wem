//! 事件协议 — daemon 推给客户端的实时事件包
//!
//! message（message.rs）存的是已经完成的对话记录；本文件描述的是
//! 「正在发生的事」：内核把过程切成一个个小包发出，界面收到一个显示一个。
//! 典型一幕：AI 回复的每个字是一个 AgentEvent::TextDelta，
//! 终端上文字一个个蹦出来，就是界面在逐包渲染。
//!
//! ## 传递方式
//!
//! 内核把事件扔进广播频道，所有连接着的客户端（TUI / 桌面端 / 网页端）
//! 各收各的副本，多端同时看同一个房间时画面保持一致。
//!
//! ## 一次对话的事件流（按发生顺序）
//!
//! ```text
//! PhaseChanged(准备) → Thinking(思考文字)* → TextDelta(回复片段)*
//!   → ToolCallBegin(要求用工具) → [PermissionRequired(等你批准)?]
//!   → ToolCallEnd(结果摘要) → PhaseChanged(回到准备) → …（循环）
//!   → Usage(本轮 token) → Done
//! ```
//!
//! ToolCallBegin.id ↔ ToolCallEnd.id 靠 id 对应，思路与
//! ToolUse/ToolResult 配对一致。
//!
//! ## 两个状态枚举的层次
//!
//! - SessionState：整个房间的粗粒度状态（闲着/干活/等批准/出错）
//! - Phase：一轮之内的细粒度阶段（准备/等模型/执行工具/完成）

use serde::{Deserialize, Serialize};

use crate::permission::{DecisionReason, RuleUpdate};

/// 会话生命周期状态
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum SessionState {
    Idle,
    Running,
    WaitingApproval,
    Completed,
    Error,
}

/// AgentLoop 内部的阶段，通过事件广播给客户端
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Initializing,
    PreparingTurn,
    StreamingModel,
    ExecutingTools,
    Completed,
    Cancelled,
    Failed,
}

impl std::fmt::Display for Phase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Phase::Initializing => "initializing",
            Phase::PreparingTurn => "preparing_turn",
            Phase::StreamingModel => "streaming_model",
            Phase::ExecutingTools => "executing_tools",
            Phase::Completed => "completed",
            Phase::Cancelled => "cancelled",
            Phase::Failed => "failed",
        })
    }
}

/// 通过 broadcast channel 发出的事件
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {    TextDelta { text: String },
    Thinking { text: String },
    ToolCallBegin { id: String, name: String, args: serde_json::Value },
    ToolCallEnd { id: String, result_summary: String },
    PermissionRequired {
        tool_name: String,
        args: serde_json::Value,
        message: String,
        reason: DecisionReason,
        suggestions: Vec<RuleUpdate>,
    },
    StepProgress { step: u32, max_steps: u32 },
    PhaseChanged { phase: Phase },
    Usage { input_tokens: u32, output_tokens: u32, context_used: u32, context_max: u32 },
    /// 系统提示（后台任务完成通知等非对话方来源的可见信息；客户端按提示条渲染）
    SystemNotice { text: String },
    /// 单个 turn 结束（一次模型调用 + 工具执行批次完成；后面可能还有
    /// 自动续跑——压缩、排队 followUp 都会让 loop 再转起来）
    TurnEnd,
    /// 整个运行尘埃落定：自动重试、压缩、排队续跑都不会再发生。
    /// UI 恢复可输入用这个（对齐 Pi 的 agent_settled 语义）
    RunSettled,
    Error { message: String },
}

/// agent.event notification 的通知体（WS 推送层 = 房间 + 事件）。
/// 事件推送与连接解耦后，所有活跃连接收到所有房间的通知，客户端按
/// 自己当前观察的房间过滤。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentEventNotification {
    pub chat_room_id: String,
    pub event: AgentEvent,
}
