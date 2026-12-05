//! AgentUpdate — 内核报告「正在发生什么」的更新。
//!
//! 字段一律用内核自己的类型：账本的消息种类、provider 上报的用量、内核的
//! 提问词汇、循环阶段。出线的形状是 wem-protocol 的 AgentEvent，由 daemon 逐档
//! 投影——两边各一份，内核加一种更新时投影先编译不过。
//!
//! 一次对话的更新流（按发生顺序）：
//! PhaseChanged(准备) → ThinkingDelta* → TextDelta*
//!   → ToolCallBegin → [PermissionRequired]? → ToolCallEnd → PhaseChanged(准备) …
//!   → Usage → RunSettled

use crate::agent::inbox::{DeliveryTiming, InboundSource};
use crate::agent::permission::{DecisionReason, RuleUpdate};

use crate::vocabulary::Usage;

use crate::agent::context::CompactStatus;
use crate::agent::ledger::{MessageKind, RunOutcome};
use crate::agent::question::Question;
use crate::vocabulary::ToolArtifactRef;

use super::LoopPhase;

#[derive(Debug, Clone)]
pub enum AgentUpdate {
    /// 模型输出的文本增量（流式逐段到达）
    TextDelta {
        text: String,
    },
    /// 思考链增量（扩展思考）
    ThinkingDelta {
        text: String,
    },
    /// 输入入队（忙时投递）：id 是排队条目的凭据，客户端据此维护排队列表
    InputQueued {
        id: String,
        text: String,
        /// 来源：决定排队区的显示与「能不能撤回」
        source: InboundSource,
        /// 投递档位：说清「下一步生效」还是「本轮结束后」
        delivery: DeliveryTiming,
    },
    /// 输入出队（被消费或用户取回）：id 与 InputQueued 配对。
    /// text 带上被消费的正文：事件自足，客户端的显示不依赖排队区里还剩这一条
    ///（条目可能因撤回/顺序不同而不在），排队区只留「撤回编辑」一个用途
    InputClaimed {
        id: String,
        text: String,
        source: InboundSource,
    },
    /// 模型发起一个工具调用，即将执行
    ToolCallBegin {
        id: String,
        name: String,
        args: serde_json::Value,
    },
    /// 工具执行中给人的进度（「编译 50%」）：不进上下文，挂到 call_id 那张卡片上
    ToolProgress {
        call_id: String,
        text: String,
    },
    /// 一个工具执行完成：result_summary 是截断后的结果内容，summary 是工具
    /// 自己给的界面摘要
    ToolCallEnd {
        id: String,
        result_summary: String,
        summary: String,
        is_error: bool,
    },
    /// 工具被权限引擎判为需要用户审批，循环挂起等待决定。
    /// approval_id 全局唯一，审批回执必须原样带回它
    PermissionRequired {
        approval_id: String,
        tool_name: String,
        args: serde_json::Value,
        message: String,
        reason: DecisionReason,
        suggestions: Vec<RuleUpdate>,
    },
    /// 循环进度：当前第几圈。圈数不设上限（上限只来自 token 预算）
    StepProgress {
        step: u32,
    },
    PhaseChanged {
        phase: LoopPhase,
    },
    /// 上下文占用与本次模型调用的用量回报。请求发出前发一次（估算，让占用
    /// 立刻跟上），本步完成后再发一次（带服务商回报）
    Usage {
        context_used: u32,
        context_max: u32,
        compact: CompactStatus,
        /// 按来源的分账（降序：「上下文被什么吃掉了」）
        by_kind: Vec<(MessageKind, u32)>,
        /// 服务商对刚完成那次调用的上报。没给就是 None：「没有」不写成全 0，
        /// 否则分不清「这次命中为零」和「还没有回报」
        report: Option<Usage>,
    },
    /// 系统提示：不进任何队列的纯广播（容灾切换、压缩停滞、回退回执）
    SystemNotice {
        text: String,
    },
    /// 结构化提问（ask_user）：客户端呈现选项，回执经 session.resolve_question
    /// 送回。auto_resolution_ms = 非阻塞问题的自动解决窗口
    UserQuestionRequired {
        questions: Vec<Question>,
        auto_resolution_ms: Option<u64>,
    },
    /// 单个 loop 结束（一次模型调用 + 一批工具执行完成；后面可能还有自动续跑）
    LoopEnd,
    /// 整个运行尘埃落定：一次 Run 恰好发一次，成功、取消、失败走同一个信号，
    /// 终态只在 outcome 里区分
    RunSettled {
        outcome: RunOutcome,
    },
    /// 出了什么事（原因）。收口信号随后由 RunSettled 发，两者职责不重叠
    Error {
        message: String,
    },
}

/// 工具结束事件里的 result_summary：截断的结果内容（16KB 上限盖得住 apply_patch 的
/// 完整 diff；更长的全文在落盘产物里，恢复会话时界面另从持久化消息取）。
/// 错误结果带 Error 前缀，有落盘产物就附上引用。
///
/// 只认账本里也有的三样（正文、是否标红、产物引用）：实时发事件与断线补发
/// 从账本重建事件，走的必须是同一个式子，补回来的才和当时发出去的一样
pub(crate) fn tool_call_end_summary(
    content: &str,
    is_error: bool,
    artifact: Option<&ToolArtifactRef>,
) -> String {
    let cap = content.floor_char_boundary(content.len().min(16_000));
    let mut summary = if is_error {
        format!("Error: {}", &content[..cap])
    } else {
        content[..cap].to_string()
    };
    if let Some(artifact) = artifact {
        summary.push('\n');
        summary.push_str(&artifact.model_reference());
    }
    summary
}
