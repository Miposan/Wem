//! 事件协议 — daemon 推给客户端的实时事件包
//!
//! 本文件描述的是
//! 「正在发生的事」：内核把过程切成一个个小包发出，界面收到一个显示一个。
//! 典型一幕：AI 回复的每个字是一个 AgentEvent::TextDelta，
//! 终端上文字一个个蹦出来，就是界面在逐包渲染。
//!
//! ## 传递方式
//!
//! 内核把事件扔进广播频道，所有连接着的客户端（TUI / 桌面端 / 网页端）
//! 各收各的副本，多端同时看同一个会话时画面保持一致。
//!
//! ## 一次对话的事件流（按发生顺序）
//!
//! ```text
//! PhaseChanged(准备) → ThinkingDelta(思考文字增量)* → TextDelta(回复片段)*
//!   → ToolCallBegin(要求用工具) → [PermissionRequired(等你批准)?]
//!   → ToolCallEnd(结果摘要) → PhaseChanged(回到准备) → …（循环）
//!   → Usage(本轮 token) → Done
//! ```
//!
//! ToolCallBegin.id ↔ ToolCallEnd.id 靠 id 对应，思路与
//! ToolUse/ToolResult 配对一致。
//!
//! ## 状态枚举的层次
//!
//! - AgentRunState：一个 Agent 当前 Run 的执行状态（空闲/运行/等确认/落定）；
//!   快照里它是 Option，None 表示成员休眠——运行时已释放，没有状态可读
//! - Phase：一轮之内的细粒度阶段（准备/等模型/执行工具/完成）

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::wire::agent::permission::{DecisionReason, RuleUpdate};
use crate::wire::agent::run::{DeliveryMode, InboundSource, RunOutcome};

/// 一个 Agent 当前 Run 的执行状态。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, TS)]
#[serde(rename_all = "snake_case")]
pub enum AgentRunState {
    Idle,
    Running,
    WaitingForUser,
    /// 一轮的收尾态（正常完成 / 取消共用：取消也是「这一轮结束了」，
    /// 与 RunOutcome::Cancelled 的区分由 RunEnded 事件携带）
    Settled,
    Error,
}

impl AgentRunState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::WaitingForUser => "waiting_for_user",
            Self::Settled => "settled",
            Self::Error => "error",
        }
    }
}

/// 一次模型调用上报的用量：这次调用的输入输出，以及输入里命中和新建缓存的部分。
/// 各协议的原始分量在 provider 的 usage 归一成这个口径（input 含命中与写入缓存），
/// 解析器构造它，界面读它出线
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, TS)]
pub struct UsageReport {
    pub input_tokens: u32,
    pub output_tokens: u32,
    #[serde(default)]
    pub cached_input_tokens: u32,
    #[serde(default)]
    pub cache_creation_input_tokens: u32,
}

/// AgentLoop 内部的阶段，通过事件广播给客户端
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, TS)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Initializing,
    PreparingStep,
    #[serde(rename = "streaming_model")]
    GeneratingModel,
    ExecutingTools,
    Completed,
    Cancelled,
    Failed,
}

impl std::fmt::Display for Phase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Phase::Initializing => "initializing",
            Phase::PreparingStep => "preparing_step",
            Phase::GeneratingModel => "streaming_model",
            Phase::ExecutingTools => "executing_tools",
            Phase::Completed => "completed",
            Phase::Cancelled => "cancelled",
            Phase::Failed => "failed",
        })
    }
}

/// 显式 Agent 订阅事件。seq 只在同一 epoch 内单调。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AgentStreamEvent {
    pub session_id: String,
    pub agent_id: String,
    pub epoch: String,
    #[ts(type = "number")]
    pub seq: u64,
    pub event: AgentEvent,
}

#[cfg(test)]
mod tests {
    use super::{AgentEvent, Phase, UsageReport};

    #[test]
    fn generating_model_keeps_wire_name() {
        assert_eq!(
            serde_json::to_string(&Phase::GeneratingModel).unwrap(),
            r#""streaming_model""#
        );
        assert_eq!(
            serde_json::from_str::<Phase>(r#""streaming_model""#).unwrap(),
            Phase::GeneratingModel
        );
        assert_eq!(Phase::GeneratingModel.to_string(), "streaming_model");
    }

    fn usage_json(report: Option<UsageReport>) -> serde_json::Value {
        serde_json::to_value(AgentEvent::Usage {
            context_used: 1_000,
            context_max: 2_000,
            compact: Default::default(),
            by_kind: Vec::new(),
            report,
        })
        .expect("serialize")
    }

    /// 没有回报时 report 这个键不出现：「没有」不能在线上写成 0
    #[test]
    fn usage_without_a_report_omits_the_field() {
        let json = usage_json(None);
        assert!(json.get("report").is_none(), "{json}");
    }

    #[test]
    fn usage_carries_the_report_when_there_is_one() {
        let json = usage_json(Some(UsageReport {
            input_tokens: 1_200,
            output_tokens: 300,
            cached_input_tokens: 1_000,
            cache_creation_input_tokens: 0,
        }));
        assert_eq!(json["report"]["input_tokens"], 1_200);
        assert_eq!(json["report"]["cached_input_tokens"], 1_000);
    }
}

/// 结构化提问的一问（ask_user）：客户端浮层呈现。答案按 id 映射回——
/// 稳定 id 让跳题 / 部分回答不错位（对标 Codex / DeepSeek）
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct UserQuestion {
    /// 稳定标识（snake_case；答案按它映射回问题）
    pub id: String,
    /// 短标题（浮层行首标签，≤12 字，如「范围」）
    pub header: String,
    /// 完整问题文字
    pub question: String,
    /// 辅助文本（随问题渲染，不进选项标签；可空）
    #[serde(default)]
    pub detail: Option<String>,
    /// 2-4 个选项（不含「其它」——客户端自动追加一个自由文本项）
    pub options: Vec<QuestionOption>,
    /// 是否允许多选（缺省单选）
    #[serde(default)]
    pub multi_select: bool,
}

/// 提问选项
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct QuestionOption {
    pub label: String,
    /// 选项说明（浮层副文字；可空）
    #[serde(default)]
    pub description: String,
}

/// 一问的答案（回执）：按 id 映射回问题。selected 是选中选项索引（多选可 >1），
/// custom 是「其它」自由文本（选中自定义项 / 单选下覆盖所选）
#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
pub struct QuestionAnswer {
    /// 对应 UserQuestion.id
    pub id: String,
    /// 选中的选项索引（多选可 >1；空 = 未选 / 跳过）
    #[serde(default)]
    pub selected: Vec<usize>,
    /// 「其它」自由文本（选中自定义项时携带）
    #[serde(default)]
    pub custom: Option<String>,
}

/// 提问回执的结束原因：区分「用户作答」「超时自动继续」「用户放弃」。
/// 只传答案会让模型与历史无法分辨「用户选了 A」和「用户没答、按推荐继续」
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum QuestionResolution {
    #[default]
    Answered,
    Auto,
    Dismissed,
}

/// 一批提问回执：答案（未答的题在这里是空 selected）+ 结束原因
#[derive(Debug, Clone, Default, Serialize, Deserialize, TS)]
pub struct QuestionReply {
    pub answers: Vec<QuestionAnswer>,
    #[serde(default)]
    pub resolution: QuestionResolution,
}

/// 通过 broadcast channel 发出的事件
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
/// 循环对外广播的全部事件（一次 run 的可见过程）。
/// 链路：AgentLoop 经 event_tx 发到会话通道 → 事件泵汇入全局通道 →
/// 每个连接的转发任务推给客户端（agent.event notification）。
/// 客户端主要消费：UI 逐字渲染、进度显示、恢复输入态。
pub enum AgentEvent {
    /// 模型输出的文本增量（流式逐段到达），UI 逐字拼接渲染
    TextDelta {
        text: String,
    },
    /// 输入入队（忙时投递）：客户端据此维护排队列表，支持回退编辑
    InputQueued {
        id: String,
        text: String,
        /// 来源：决定排队区的显示与「能不能撤回」
        source: InboundSource,
        /// 投递档位：排队区要说清「下一步生效」还是「本轮结束后」
        delivery: DeliveryMode,
    },
    /// 输入出队（被消费或用户取回）：客户端从排队列表移除
    InputClaimed {
        id: String,
        /// 被消费的正文：事件自足，客户端不依赖排队区里还剩这一条
        text: String,
        /// 来源：被消费的条目是什么。客户端据此选渲染样式——
        /// 机器事件（任务完成 / 定时唤醒）进上下文但不进对话流
        source: InboundSource,
    },
    /// 思考链增量（扩展思考），UI 渲染为独立的思考块
    ThinkingDelta {
        text: String,
    },
    /// 模型发起一个工具调用，即将开始执行（id 用于与 ToolCallEnd 配对）
    ToolCallBegin {
        id: String,
        name: String,
        args: serde_json::Value,
    },
    /// 工具执行中给人的进度（「编译 50%」「端口就绪」）：不进上下文、不限次数，
    /// call_id 用于挂到对应的工具卡片上
    ToolProgress {
        call_id: String,
        text: String,
    },
    /// 一个工具执行完成，带结果内容截断（result_summary，UI 渲染 diff 等用）
    /// 和工具生成的界面摘要（summary，一句话说这次干了什么；客户端直接画）
    ToolCallEnd {
        id: String,
        result_summary: String,
        /// 工具给的界面摘要（旧客户端缺省为空）
        #[serde(default)]
        summary: String,
        /// 结果是否标红（结构化，客户端不必猜文案前缀；旧客户端缺省 false）
        #[serde(default)]
        is_error: bool,
    },
    /// 工具被权限引擎判为需要用户审批，循环挂起等待决定。
    /// approval_id 全局唯一；session.resolve_permission 必须原样回传它，
    /// 由会话精确路由到主 agent 或对应子 agent 的 pending 槽
    PermissionRequired {
        approval_id: String,
        tool_name: String,
        args: serde_json::Value,
        message: String,
        reason: DecisionReason,
        suggestions: Vec<RuleUpdate>,
    },
    /// 循环进度：当前第几圈。max_steps 恒为 0 = 不限圈数（只显示用）
    StepProgress {
        step: u32,
        max_steps: u32,
    },
    /// 循环阶段切换（见 Phase 枚举），UI 的过程状态显示
    PhaseChanged {
        phase: Phase,
    },
    /// 上下文占用：现在用了多少、窗口多大、后台压缩的状态（状态栏轻量标记：
    /// Running=后台摘要中，Pending=待应用）、按来源的分账（「上下文被什么吃掉了」，
    /// 降序）。请求发出前发一次（估算，让占用立刻跟上），本步完成后再发一次。
    /// report 是服务商对刚完成那次模型调用上报的用量，只有本步完成后才有。服务商
    /// 没给用量时这一项不出现：「没有」不能写成 0，否则界面分不清「这次命中
    /// 为零」和「还没有回报」
    Usage {
        context_used: u32,
        context_max: u32,
        #[serde(default)]
        compact: crate::wire::agent::context::CompactStatus,
        #[serde(default)]
        by_kind: Vec<(crate::wire::agent::message::MessageKind, u32)>,
        #[ts(optional)]
        #[serde(default, skip_serializing_if = "Option::is_none")]
        report: Option<UsageReport>,
    },
    /// 系统提示（后台任务完成通知等非对话方来源的可见信息；客户端按提示条渲染）
    SystemNotice {
        text: String,
    },
    /// 结构化提问（ask_user）：客户端浮层呈现选项，回执经
    /// session.resolve_question 送回（每问的答案，按 id 映射）。
    /// auto_resolution_ms = 非阻塞问题的自动解决窗口：客户端到点若用户未答，
    /// 用推荐项（首个选项）自动提交，让 agent 用最佳判断继续（可被输入打断）
    UserQuestionRequired {
        questions: Vec<UserQuestion>,
        #[serde(default)]
        #[ts(type = "number | null")]
        auto_resolution_ms: Option<u64>,
    },
    /// 单个 loop 结束（一次模型调用 + 工具执行批次完成；后面可能还有
    /// 自动续跑——压缩、排队 followUp 都会让 loop 再转起来）
    LoopEnd,
    /// 整个运行尘埃落定：自动重试、压缩、排队续跑都不会再发生。
    /// 一次 Run 恰好发一次——成功、取消、失败走同一个信号，终态只在
    /// outcome 里区分。收口与「出了什么事」分成两个事件：Error 只说原因，
    /// 客户端不必自己记住「刚才的 Error 算不算这一轮结束」（对齐 Pi 的
    /// agent_settled 语义）
    RunSettled {
        outcome: RunOutcome,
    },
    Error {
        message: String,
    },
}
