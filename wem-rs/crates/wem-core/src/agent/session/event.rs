//! AgentEvent + Phase + SessionState — 流式事件与生命周期状态

use serde::{Deserialize, Serialize};

use crate::agent::permission::{DecisionReason, RuleUpdate};

/// 会话的生命周期状态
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

impl Phase {
    pub fn from_loop_phase(lp: crate::agent::loop_runner::LoopPhase) -> Self {
        use crate::agent::loop_runner::LoopPhase;
        match lp {
            LoopPhase::Initializing => Phase::Initializing,
            LoopPhase::PreparingTurn => Phase::PreparingTurn,
            LoopPhase::StreamingModel => Phase::StreamingModel,
            LoopPhase::ExecutingTools => Phase::ExecutingTools,
            LoopPhase::Completed => Phase::Completed,
            LoopPhase::Cancelled => Phase::Cancelled,
            LoopPhase::Failed => Phase::Failed,
        }
    }
}

/// 通过 broadcast channel 发出的事件
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    TextDelta { text: String },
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
    Done,
    Error { message: String },
}
