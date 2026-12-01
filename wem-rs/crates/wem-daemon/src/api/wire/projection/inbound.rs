//! 入线投影：线上对象 → 内核对象。两边定义的分工见 mod.rs。
//!
//! 一条 RPC 带进来的词是接口形状（wem-protocol），内核只收自己那套。这一份是
//! 唯一的翻译处：线上多一个变体、一个字段时，这里先编译不过，逼着决定内核要不要
//! 跟着变。出线方向在 outbound.rs。

use wem_agent::agent::inbox::DeliveryTiming;
use wem_agent::agent::permission::{ApprovalDecision, RuleValue};
use wem_agent::agent::runtime::AgentConfig;
use wem_protocol::wire::agent::permission;
use wem_protocol::wire::agent::run::DeliveryMode;
use wem_protocol::wire::agent::session::CreateSessionRequest;
use wem_protocol::wire::knowledge::{BlockChange, BlockNode, Position};

// ─── 会话创建 ──────────────────────────────────────────────────

/// sessions.create 的请求 → 会话的能力配置。可选字段覆盖缺省，空串按「没设」
/// 处理（system_prompt / thinking 都是空串等于恢复默认）
pub(crate) fn agent_config(request: CreateSessionRequest) -> AgentConfig {
    let CreateSessionRequest {
        model,
        temperature,
        system_prompt,
        folder,
        allowed_tools,
        global,
        thinking,
        enabled_sources,
    } = request;
    let mut config = AgentConfig::default();
    if let Some(model) = model {
        config.model = model;
    }
    if let Some(temperature) = temperature {
        config.temperature = temperature;
    }
    if let Some(prompt) = system_prompt {
        config.system_prompt_override = if prompt.is_empty() {
            None
        } else {
            Some(prompt)
        };
    }
    if let Some(folder) = folder {
        config.working_dir = std::path::PathBuf::from(folder);
    }
    if let Some(tools) = allowed_tools {
        config.allowed_tools = tools;
    }
    if global.unwrap_or(false) {
        config.is_global = true;
    }
    if let Some(thinking) = thinking {
        config.thinking = if thinking.is_empty() {
            None
        } else {
            Some(thinking)
        };
    }
    if let Some(sources) = enabled_sources {
        config.enabled_sources = sources;
    }
    config
}

// ─── 投递与审批回执 ────────────────────────────────────────────

/// 忙时投递档位：两档一一对应。None = 协议缺省（follow_up）
pub(crate) fn delivery_timing(mode: Option<DeliveryMode>) -> Option<DeliveryTiming> {
    mode.map(|mode| match mode {
        DeliveryMode::Steer => DeliveryTiming::NextStep,
        DeliveryMode::FollowUp => DeliveryTiming::NextTurn,
    })
}

/// 权限弹窗的选择（四态）→ 内核的判决回执
pub(crate) fn approval_decision(decision: permission::ApprovalDecision) -> ApprovalDecision {
    match decision {
        permission::ApprovalDecision::AllowOnce => ApprovalDecision::AllowOnce,
        permission::ApprovalDecision::AllowAlways { rule } => ApprovalDecision::AllowAlways {
            rule: rule_value(rule),
        },
        permission::ApprovalDecision::Deny => ApprovalDecision::Deny,
        permission::ApprovalDecision::DenyAlways { rule } => ApprovalDecision::DenyAlways {
            rule: rule_value(rule),
        },
    }
}

/// 规则值 → 内核的规则值
fn rule_value(value: permission::RuleValue) -> RuleValue {
    let permission::RuleValue {
        tool_name,
        rule_content,
    } = value;
    RuleValue {
        tool_name,
        rule_content,
    }
}

// ─── 用户上下文 ────────────────────────────────────────────────

/// 客户端上报的用户当前状态 → 内核的环境层输入
pub(crate) fn user_context(
    context: wem_protocol::wire::agent::context::UserContext,
) -> wem_agent::agent::context::UserContext {
    let wem_protocol::wire::agent::context::UserContext { ide_context } = context;
    wem_agent::agent::context::UserContext { ide_context }
}

// ─── 知识库：块操作 ────────────────────────────────────────────

/// 线上传进来的一个块 → 知识库的块：六个字段一一对应，子块跟着翻
pub(crate) fn block_node(block: BlockNode) -> wem_knowledge::tree::BlockNode {
    let BlockNode {
        id,
        block_type,
        content,
        reference,
        props,
        children,
    } = block;
    wem_knowledge::tree::BlockNode {
        id,
        block_type,
        content,
        reference,
        props,
        children: children.into_iter().map(block_node).collect(),
    }
}

/// 放到哪里 → 知识库的位置：三个字段一一对应
pub(crate) fn position(at: Position) -> wem_knowledge::editing::Position {
    let Position {
        parent,
        after,
        before,
    } = at;
    wem_knowledge::editing::Position {
        parent,
        after,
        before,
    }
}

/// 要改哪些地方 → 知识库的改动：五个字段一一对应。「键不出现就是不动」在解参数时
/// 已经分过，这里只搬。
pub(crate) fn block_change(change: BlockChange) -> wem_knowledge::editing::BlockChange {
    let BlockChange {
        block_type,
        content,
        reference,
        set_props,
        remove_props,
    } = change;
    wem_knowledge::editing::BlockChange {
        block_type,
        content,
        reference,
        set_props,
        remove_props,
    }
}
