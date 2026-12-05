//! 线上对象的投影（测试替身专用）
//!
//! MemoryDaemon 扮演的是 daemon 的角色：内核给的是账本消息与内核侧读模型，
//! 客户端要的是线上形状。正式实现里这一步在 wem-daemon/src/api/wire/projection.rs；
//! 那里属于服务端进程，TUI 不依赖它，所以替身自己翻一遍——两处形状必须一致，
//! 改了线上字段两处都要跟着改。

use wem_agent::agent::context::ContextView;
use wem_agent::agent::ledger::LedgerMessage;
use wem_agent::agent::question::Question;
use wem_agent::agent::sessions::session::{AgentView, SessionView};
use wem_agent::repo::session_repo::{HistoryEntry, HistoryPage};
use wem_protocol::settings::ContextPolicy;
use wem_protocol::wire::agent::config::AgentConfig;
use wem_protocol::wire::agent::context::{
    CompactStatus, ContextEntry, ContextEntryStats, ContextRuntime, ContextSnapshot,
    ContextTokenUsage, ContextToolDefinition, ContextToolSet, ContextUsageSample,
};
use wem_protocol::wire::agent::event::{AgentRunState, QuestionOption, UserQuestion};

use wem_protocol::wire::agent::kind::AgentKind;
use wem_protocol::wire::agent::pending::{PendingApprovalSnapshot, PendingQuestionSnapshot};
use wem_protocol::wire::agent::permission::{
    ApprovalDecision, Behavior, DecisionReason, PermissionRule, PermissionSnapshot, RuleSource,
    RuleUpdate, RuleValue,
};
use wem_protocol::wire::agent::rewind::{RewindPoint, RewindPointKind};
use wem_protocol::wire::agent::run::{QueuedInput, RunEnded, RunOutcome};
use wem_protocol::wire::agent::session::{
    CreateSessionRequest, RosterEntry, SessionRoster, SessionSnapshot, SessionSummary,
};
use wem_protocol::wire::agent::snapshot::AgentUsageSnapshot;
use wem_protocol::wire::agent::snapshot::{
    AgentHistoryEntry, AgentHistoryPage, AgentSnapshot, TaskOutputResult,
};
use wem_protocol::wire::agent::stats::StatsSnapshot;
use wem_protocol::{ContentBlock, Message, MessageKind, MessageSender, ToolArtifactRef};

pub(crate) fn message_view(message: &LedgerMessage) -> Message {
    let (sender, kind, content) = message.parts();
    let sender = MessageSender::new(sender.as_str());
    let blocks = content.iter().map(block_view).collect::<Vec<_>>();
    match kind {
        wem_agent::agent::ledger::MessageKind::User => Message::user_blocks(sender, blocks),
        wem_agent::agent::ledger::MessageKind::Assistant => {
            Message::assistant_blocks(sender, blocks)
        }
        wem_agent::agent::ledger::MessageKind::ToolResult => Message::tool_results(sender, blocks),
        wem_agent::agent::ledger::MessageKind::Environment => {
            Message::environment(text_of(&blocks))
        }
        wem_agent::agent::ledger::MessageKind::Hook => Message::hook(text_of(&blocks)),
        wem_agent::agent::ledger::MessageKind::Compact => {
            Message::compact(sender, text_of(&blocks))
        }
        wem_agent::agent::ledger::MessageKind::SubAgent => {
            Message::sub_agent(sender, text_of(&blocks))
        }
        wem_agent::agent::ledger::MessageKind::Notice => Message::notice(sender, text_of(&blocks)),
    }
}

fn block_view(block: &wem_agent_core::vocabulary::ContentBlock) -> ContentBlock {
    match block {
        wem_agent_core::vocabulary::ContentBlock::Text { text } => {
            ContentBlock::Text { text: text.clone() }
        }
        wem_agent_core::vocabulary::ContentBlock::Thinking { text, signature } => {
            ContentBlock::Thinking {
                text: text.clone(),
                signature: signature.clone(),
            }
        }
        wem_agent_core::vocabulary::ContentBlock::ToolUse { id, name, input } => {
            ContentBlock::ToolUse {
                id: id.clone(),
                name: name.clone(),
                input: input.clone(),
            }
        }
        wem_agent_core::vocabulary::ContentBlock::ToolResult {
            tool_use_id,
            content,
            is_error,
            artifact,
        } => ContentBlock::ToolResult {
            tool_use_id: tool_use_id.clone(),
            content: content.iter().map(block_view).collect(),
            is_error: *is_error,
            artifact: artifact.as_ref().map(|artifact| {
                let wem_agent_core::vocabulary::ToolArtifactRef {
                    path,
                    original_bytes,
                } = artifact;
                ToolArtifactRef {
                    path: path.clone(),
                    original_bytes: *original_bytes,
                }
            }),
        },
        wem_agent_core::vocabulary::ContentBlock::Image { path } => {
            ContentBlock::Image { path: path.clone() }
        }
    }
}

fn kind_view(kind: wem_agent::agent::ledger::MessageKind) -> MessageKind {
    match kind {
        wem_agent::agent::ledger::MessageKind::User => MessageKind::User,
        wem_agent::agent::ledger::MessageKind::Assistant => MessageKind::Assistant,
        wem_agent::agent::ledger::MessageKind::ToolResult => MessageKind::ToolResult,
        wem_agent::agent::ledger::MessageKind::Environment => MessageKind::Environment,
        wem_agent::agent::ledger::MessageKind::Hook => MessageKind::Hook,
        wem_agent::agent::ledger::MessageKind::Compact => MessageKind::Compact,
        wem_agent::agent::ledger::MessageKind::SubAgent => MessageKind::SubAgent,
        wem_agent::agent::ledger::MessageKind::Notice => MessageKind::Notice,
    }
}

fn text_of(blocks: &[ContentBlock]) -> String {
    let mut text = String::new();
    for block in blocks {
        match block {
            ContentBlock::Text { text: part } => text.push_str(part),
            other => panic!("文本类消息里出现非正文块: {other:?}"),
        }
    }
    text
}

pub(crate) fn history_page_view(page: &HistoryPage) -> AgentHistoryPage {
    let HistoryPage {
        entries,
        next_cursor,
    } = page;
    AgentHistoryPage {
        entries: entries.iter().map(history_entry_view).collect(),
        next_cursor: next_cursor.clone(),
    }
}

fn history_entry_view(entry: &HistoryEntry) -> AgentHistoryEntry {
    match entry {
        HistoryEntry::Message { seq, message } => AgentHistoryEntry::Message {
            seq: *seq,
            message: message_view(message),
        },
        HistoryEntry::CompactBoundary {
            seq,
            summary_preview,
            replaced_through_seq,
        } => AgentHistoryEntry::CompactBoundary {
            seq: *seq,
            summary_preview: summary_preview.clone(),
            replaced_through_seq: *replaced_through_seq,
        },
        HistoryEntry::Cleared { seq } => AgentHistoryEntry::Cleared { seq: *seq },
        HistoryEntry::Rewound {
            seq,
            target_seq,
            reason,
        } => AgentHistoryEntry::Rewound {
            seq: *seq,
            target_seq: *target_seq,
            reason: reason.clone(),
        },
        HistoryEntry::RunEnded { seq, run } => AgentHistoryEntry::RunEnded {
            seq: *seq,
            run: run_ended_view(run),
        },
    }
}

pub(crate) fn agent_view(view: &AgentView) -> AgentSnapshot {
    let AgentView {
        session_id,
        agent_id,
        kind,
        parent,
        name,
        summary,
        run_state,
        config,
        history,
        stream_epoch,
        last_seq,
        pending_approval,
        pending_question,
        usage,
        last_run,
    } = view;
    AgentSnapshot {
        session_id: session_id.clone(),
        agent_id: agent_id.clone(),
        kind: agent_kind_view(*kind),
        parent: parent.clone(),
        name: name.clone(),
        summary: summary.clone(),
        run_state: run_state.map(run_state_view),
        config: agent_config_view(config),
        history: history_page_view(history),
        stream_epoch: stream_epoch.clone(),
        last_seq: *last_seq,
        resumed_from: None,
        pending_approval: pending_approval.as_ref().map(approval_view),
        pending_question: pending_question.as_ref().map(question_request_view),
        usage: usage_view(usage),
        last_run: last_run.as_ref().map(run_ended_view),
    }
}

pub(crate) fn session_view(view: &SessionView) -> SessionSnapshot {
    let SessionView {
        session_id,
        folder,
        roster,
        queued_inputs,
        tools_generation,
        main_agent,
    } = view;
    SessionSnapshot {
        session_id: session_id.clone(),
        folder: folder.clone(),
        roster: roster_view(roster),
        queued_inputs: queued_inputs.iter().map(queued_input_view).collect(),
        tools_generation: *tools_generation,
        main_agent: agent_view(main_agent),
    }
}

pub(crate) fn roster_entry_view(
    entry: &wem_agent::agent::sessions::session::RosterEntry,
) -> RosterEntry {
    let wem_agent::agent::sessions::session::RosterEntry {
        id,
        agent_id,
        name,
        summary,
        status,
        model,
        running_tasks,
    } = entry;
    RosterEntry {
        id: id.clone(),
        agent_id: agent_id.clone(),
        name: name.clone(),
        summary: summary.clone(),
        status: status.clone(),
        model: model.clone(),
        running_tasks: *running_tasks,
    }
}

pub(crate) fn roster_view(
    roster: &wem_agent::agent::sessions::session::SessionRoster,
) -> SessionRoster {
    let wem_agent::agent::sessions::session::SessionRoster {
        main_agent,
        sub_agents,
        tasks,
    } = roster;
    SessionRoster {
        main_agent: roster_entry_view(main_agent),
        sub_agents: sub_agents.iter().map(roster_entry_view).collect(),
        tasks: tasks.iter().map(roster_entry_view).collect(),
    }
}

fn approval_view(request: &wem_agent::agent::runtime::ApprovalRequest) -> PendingApprovalSnapshot {
    let wem_agent::agent::runtime::ApprovalRequest {
        approval_id,
        tool_name,
        args,
        message,
        reason,
        suggestions,
    } = request;
    PendingApprovalSnapshot {
        approval_id: approval_id.clone(),
        tool_name: tool_name.clone(),
        args: args.clone(),
        message: message.clone(),
        reason: decision_reason_view(reason),
        suggestions: suggestions.iter().map(rule_update_view).collect(),
    }
}

fn question_request_view(
    request: &wem_agent::agent::runtime::QuestionRequest,
) -> PendingQuestionSnapshot {
    let wem_agent::agent::runtime::QuestionRequest {
        questions,
        auto_resolution_ms,
    } = request;
    PendingQuestionSnapshot {
        questions: questions.iter().map(user_question_view).collect(),
        auto_resolution_ms: *auto_resolution_ms,
    }
}

pub(crate) fn user_question_view(question: &Question) -> UserQuestion {
    let Question {
        id,
        header,
        question,
        detail,
        options,
        multi_select,
    } = question;
    UserQuestion {
        id: id.clone(),
        header: header.clone(),
        question: question.clone(),
        detail: detail.clone(),
        options: options
            .iter()
            .map(|option| QuestionOption {
                label: option.label.clone(),
                description: option.description.clone(),
            })
            .collect(),
        multi_select: *multi_select,
    }
}

pub(crate) fn context_view(
    view: &ContextView,
    session_id: &str,
    agent_id: &str,
) -> ContextSnapshot {
    let ContextView {
        model,
        context,
        stats,
        usage,
    } = view;
    let wem_agent::agent::context::UsageSamples {
        used,
        max,
        compact,
        system_tokens,
        tools_tokens,
        runtime_tokens,
        hooks_tokens,
        messages_tokens,
        by_kind: _,
        tools_over_budget,
        last_usage,
        recent_usage,
    } = usage;
    // 线上形状把 system 与工具声明也排成条目；内核里它们是字段，固定最前两位
    let mut entries: Vec<ContextEntry> = Vec::with_capacity(context.entries.len() + 2);
    entries.push(ContextEntry::System(context.system.clone()));
    entries.push(tool_set_view(&context.tool_set));
    entries.extend(context.entries.iter().map(context_entry_view));
    ContextSnapshot {
        session_id: session_id.to_string(),
        agent_id: agent_id.to_string(),
        model: model.clone(),
        entries,
        stats: ContextEntryStats {
            environment_count: stats.environment_count,
            message_count: stats.message_count,
            message_by_kind: stats
                .by_kind
                .iter()
                .map(|(kind, count)| (kind_view(*kind), *count))
                .collect(),
            message_by_sender: stats.by_sender.clone(),
        },
        tokens: ContextTokenUsage {
            system: *system_tokens,
            tools: *tools_tokens,
            runtime: *runtime_tokens,
            hooks: *hooks_tokens,
            messages: *messages_tokens,
            total: *used,
            budget: *max,
            tools_over_budget: *tools_over_budget,
        },
        compact: compact_view(*compact),
        last_usage: usage_sample_view(last_usage),
        recent_usage: recent_usage.iter().map(usage_sample_view).collect(),
    }
}

fn compact_view(status: wem_agent::agent::context::CompactStatus) -> CompactStatus {
    match status {
        wem_agent::agent::context::CompactStatus::Idle => CompactStatus::Idle,
        wem_agent::agent::context::CompactStatus::Running => CompactStatus::Running,
        wem_agent::agent::context::CompactStatus::Pending => CompactStatus::Pending,
    }
}

fn usage_sample_view(sample: &wem_agent::agent::context::UsageSample) -> ContextUsageSample {
    let wem_agent::agent::context::UsageSample {
        input_tokens,
        output_tokens,
        cached_input_tokens,
        cache_creation_input_tokens,
        context_used,
        context_budget,
        system_tokens,
        tools_tokens,
        runtime_tokens,
        hooks_tokens,
        messages_tokens,
    } = sample;
    ContextUsageSample {
        input_tokens: *input_tokens,
        output_tokens: *output_tokens,
        cached_input_tokens: *cached_input_tokens,
        cache_creation_input_tokens: *cache_creation_input_tokens,
        context_used: *context_used,
        context_budget: *context_budget,
        system_tokens: *system_tokens,
        tools_tokens: *tools_tokens,
        runtime_tokens: *runtime_tokens,
        hooks_tokens: *hooks_tokens,
        messages_tokens: *messages_tokens,
    }
}

pub(crate) fn stats_view(snapshot: &wem_agent::agent::tool_stats::StatsSnapshot) -> StatsSnapshot {
    let wem_agent::agent::tool_stats::StatsSnapshot {
        total_steps,
        total_tokens_in,
        total_tokens_out,
        completed,
        errors,
        cancelled,
        tools,
    } = snapshot;
    StatsSnapshot {
        total_steps: *total_steps,
        total_tokens_in: *total_tokens_in,
        total_tokens_out: *total_tokens_out,
        completed: *completed,
        errors: *errors,
        cancelled: *cancelled,
        tools: tools
            .iter()
            .map(|(name, stat)| (name.clone(), stat.calls, stat.errors))
            .collect(),
    }
}

pub(crate) fn session_summary_view(
    summary: &wem_agent::repo::session_repo::SessionSummary,
) -> SessionSummary {
    let wem_agent::repo::session_repo::SessionSummary {
        id,
        title,
        updated_at,
        message_count,
        folder,
    } = summary;
    SessionSummary {
        id: id.clone(),
        title: title.clone(),
        updated_at: updated_at.clone(),
        message_count: *message_count,
        folder: folder.clone(),
    }
}

pub(crate) fn task_output_view(output: Option<&str>) -> TaskOutputResult {
    TaskOutputResult {
        output: output.unwrap_or_default().to_string(),
        has_output: output.is_some(),
    }
}

// ─── 身份、配置、运行事实与权限 ─────────────────────────────────

pub(crate) fn agent_kind_view(kind: wem_agent::agent::AgentKind) -> AgentKind {
    match kind {
        wem_agent::agent::AgentKind::Main => AgentKind::Main,
        wem_agent::agent::AgentKind::Sub => AgentKind::Sub,
    }
}

fn run_state_view(state: wem_agent::agent::runtime::AgentRunState) -> AgentRunState {
    match state {
        wem_agent::agent::runtime::AgentRunState::Idle => AgentRunState::Idle,
        wem_agent::agent::runtime::AgentRunState::Running => AgentRunState::Running,
        wem_agent::agent::runtime::AgentRunState::WaitingForUser => AgentRunState::WaitingForUser,
        wem_agent::agent::runtime::AgentRunState::Settled => AgentRunState::Settled,
        wem_agent::agent::runtime::AgentRunState::Error => AgentRunState::Error,
    }
}

fn agent_config_view(config: &wem_agent::agent::config::AgentConfig) -> AgentConfig {
    let wem_agent::agent::config::AgentConfig {
        model,
        temperature,
        allowed_tools,
        system_prompt_override,
        working_dir,
        context_policy,
        is_global,
        thinking,
        fallback_model,
        budget_tokens,
        enabled_sources,
    } = config;
    AgentConfig {
        model: model.clone(),
        temperature: *temperature,
        allowed_tools: allowed_tools.clone(),
        system_prompt_override: system_prompt_override.clone(),
        working_dir: working_dir.clone(),
        context_policy: context_policy.as_ref().map(context_policy_view),
        is_global: *is_global,
        thinking: thinking.clone(),
        fallback_model: fallback_model.clone(),
        budget_tokens: *budget_tokens,
        enabled_sources: enabled_sources.clone(),
    }
}

fn context_policy_view(policy: &wem_agent::agent::context::ContextPolicy) -> ContextPolicy {
    let wem_agent::agent::context::ContextPolicy {
        compact_threshold,
        compact_model,
        compact_keep_tail,
        compact_max_retries,
        memory_auto_retrieve,
        include_environment,
        tool_schema_budget,
    } = policy;
    ContextPolicy {
        compact_threshold: *compact_threshold,
        compact_model: compact_model.clone(),
        compact_keep_tail: *compact_keep_tail,
        compact_max_retries: *compact_max_retries,
        memory_auto_retrieve: *memory_auto_retrieve,
        include_environment: *include_environment,
        tool_schema_budget: *tool_schema_budget,
    }
}

fn run_ended_view(run: &wem_agent::agent::ledger::RunEnded) -> RunEnded {
    let wem_agent::agent::ledger::RunEnded { outcome, error, at } = run;
    RunEnded {
        outcome: match outcome {
            wem_agent::agent::ledger::RunOutcome::Completed => RunOutcome::Completed,
            wem_agent::agent::ledger::RunOutcome::Cancelled => RunOutcome::Cancelled,
            wem_agent::agent::ledger::RunOutcome::Failed => RunOutcome::Failed,
        },
        error: error.clone(),
        at: at.clone(),
    }
}

fn queued_input_view(input: &wem_agent::agent::inbox::QueuedInput) -> QueuedInput {
    let wem_agent::agent::inbox::QueuedInput { id, text, timing } = input;
    QueuedInput {
        id: id.clone(),
        text: text.clone(),
        timing: match timing {
            wem_agent::agent::inbox::DeliveryTiming::NextStep => "next_step",
            wem_agent::agent::inbox::DeliveryTiming::NextTurn => "next_turn",
        }
        .to_string(),
    }
}

fn usage_view(samples: &wem_agent::agent::context::UsageSamples) -> AgentUsageSnapshot {
    AgentUsageSnapshot {
        input_tokens: samples.last_usage.input_tokens,
        output_tokens: samples.last_usage.output_tokens,
        cached_input_tokens: samples.last_usage.cached_input_tokens,
        cache_creation_input_tokens: samples.last_usage.cache_creation_input_tokens,
        context_used: samples.used,
        context_max: samples.max,
    }
}

fn rule_value_view(value: &wem_agent::agent::permission::RuleValue) -> RuleValue {
    let wem_agent::agent::permission::RuleValue {
        tool_name,
        rule_content,
    } = value;
    RuleValue {
        tool_name: tool_name.clone(),
        rule_content: rule_content.clone(),
    }
}

fn rule_source_view(source: wem_agent::agent::permission::RuleSource) -> RuleSource {
    match source {
        wem_agent::agent::permission::RuleSource::Global => RuleSource::Global,
        wem_agent::agent::permission::RuleSource::Folder => RuleSource::Folder,
        wem_agent::agent::permission::RuleSource::Session => RuleSource::Session,
    }
}

fn behavior_view(behavior: wem_agent::agent::permission::Behavior) -> Behavior {
    match behavior {
        wem_agent::agent::permission::Behavior::Allow => Behavior::Allow,
        wem_agent::agent::permission::Behavior::Deny => Behavior::Deny,
        wem_agent::agent::permission::Behavior::Ask => Behavior::Ask,
    }
}

fn permission_rule_view(rule: &wem_agent::agent::permission::PermissionRule) -> PermissionRule {
    let wem_agent::agent::permission::PermissionRule {
        source,
        behavior,
        value,
    } = rule;
    PermissionRule {
        source: rule_source_view(*source),
        behavior: behavior_view(*behavior),
        value: rule_value_view(value),
    }
}

fn decision_reason_view(reason: &wem_agent::agent::permission::DecisionReason) -> DecisionReason {
    match reason {
        wem_agent::agent::permission::DecisionReason::Rule { rule } => DecisionReason::Rule {
            rule: permission_rule_view(rule),
        },
        wem_agent::agent::permission::DecisionReason::SafetyCheck { reason } => {
            DecisionReason::SafetyCheck {
                reason: reason.clone(),
            }
        }
        wem_agent::agent::permission::DecisionReason::Bypass => DecisionReason::Bypass,
        wem_agent::agent::permission::DecisionReason::Default => DecisionReason::Default,
    }
}

fn rule_update_view(update: &wem_agent::agent::permission::RuleUpdate) -> RuleUpdate {
    match update {
        wem_agent::agent::permission::RuleUpdate::AddRules {
            destination,
            rules,
            behavior,
        } => RuleUpdate::AddRules {
            destination: rule_source_view(*destination),
            rules: rules.iter().map(rule_value_view).collect(),
            behavior: behavior_view(*behavior),
        },
        wem_agent::agent::permission::RuleUpdate::RemoveRules {
            destination,
            rules,
            behavior,
        } => RuleUpdate::RemoveRules {
            destination: rule_source_view(*destination),
            rules: rules.iter().map(rule_value_view).collect(),
            behavior: behavior_view(*behavior),
        },
    }
}

pub(crate) fn permission_snapshot_view(
    snapshot: &wem_agent::agent::permission::PermissionSnapshot,
) -> PermissionSnapshot {
    let wem_agent::agent::permission::PermissionSnapshot { bypass, rules } = snapshot;
    PermissionSnapshot {
        bypass: *bypass,
        rules: rules.iter().map(permission_rule_view).collect(),
    }
}

pub(crate) fn rewind_point_view(point: &wem_agent::repo::session_repo::RewindPoint) -> RewindPoint {
    let wem_agent::repo::session_repo::RewindPoint {
        id,
        kind,
        created_at,
        label,
        snapshot_point,
        files,
    } = point;
    RewindPoint {
        id: id.clone(),
        kind: match kind {
            wem_agent::repo::session_repo::RewindPointKind::UserMessage => {
                RewindPointKind::UserMessage
            }
            wem_agent::repo::session_repo::RewindPointKind::AssistantMessage => {
                RewindPointKind::AssistantMessage
            }
        },
        created_at: created_at.clone(),
        label: label.clone(),
        snapshot_point: snapshot_point.clone(),
        files: files.clone(),
    }
}

// ─── 请求方向：线上词汇 → 内核词汇 ──────────────────────────────

pub(crate) fn agent_config_from_request(
    request: CreateSessionRequest,
) -> wem_agent::agent::config::AgentConfig {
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
    let mut config = wem_agent::agent::config::AgentConfig::default();
    if let Some(model) = model {
        config.model = model;
    }
    if let Some(temperature) = temperature {
        config.temperature = temperature;
    }
    if let Some(prompt) = system_prompt {
        config.system_prompt_override = (!prompt.is_empty()).then_some(prompt);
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
        config.thinking = (!thinking.is_empty()).then_some(thinking);
    }
    if let Some(sources) = enabled_sources {
        config.enabled_sources = sources;
    }
    config
}

pub(crate) fn delivery_timing(
    mode: wem_protocol::wire::agent::run::DeliveryMode,
) -> wem_agent::agent::inbox::DeliveryTiming {
    match mode {
        wem_protocol::wire::agent::run::DeliveryMode::Steer => {
            wem_agent::agent::inbox::DeliveryTiming::NextStep
        }
        wem_protocol::wire::agent::run::DeliveryMode::FollowUp => {
            wem_agent::agent::inbox::DeliveryTiming::NextTurn
        }
    }
}

pub(crate) fn approval_decision(
    decision: ApprovalDecision,
) -> wem_agent::agent::permission::ApprovalDecision {
    use wem_agent::agent::permission::ApprovalDecision as Kernel;
    let rule = |value: wem_protocol::wire::agent::permission::RuleValue| {
        let wem_protocol::wire::agent::permission::RuleValue {
            tool_name,
            rule_content,
        } = value;
        wem_agent::agent::permission::RuleValue {
            tool_name,
            rule_content,
        }
    };
    match decision {
        ApprovalDecision::AllowOnce => Kernel::AllowOnce,
        ApprovalDecision::AllowAlways { rule: value } => Kernel::AllowAlways { rule: rule(value) },
        ApprovalDecision::Deny => Kernel::Deny,
        ApprovalDecision::DenyAlways { rule: value } => Kernel::DenyAlways { rule: rule(value) },
    }
}

pub(crate) fn user_context(
    context: wem_protocol::wire::agent::context::UserContext,
) -> wem_agent::agent::context::UserContext {
    let wem_protocol::wire::agent::context::UserContext { ide_context } = context;
    wem_agent::agent::context::UserContext { ide_context }
}

fn context_entry_view(entry: &wem_agent::agent::context::ContextEntry) -> ContextEntry {
    match entry {
        wem_agent::agent::context::ContextEntry::Runtime { initial, content } => {
            ContextEntry::Runtime(ContextRuntime {
                initial: *initial,
                content: content.clone(),
            })
        }
        wem_agent::agent::context::ContextEntry::Hook(message) => {
            ContextEntry::Hook(message_view(message))
        }
        wem_agent::agent::context::ContextEntry::Message(message) => {
            ContextEntry::Message(message_view(message))
        }
    }
}

/// 工具声明 → 线上条目（与 daemon 的投影同一份形状）
fn tool_set_view(tool_set: &wem_agent::agent::tools::AgentToolSet) -> ContextEntry {
    ContextEntry::ToolSet(ContextToolSet {
        generation: tool_set.generation(),
        deferred_sources: tool_set.deferred_source_ids().to_vec(),
        tools: tool_set
            .defs()
            .iter()
            .map(|tool| ContextToolDefinition {
                name: tool.name.clone(),
                description: tool.description.clone(),
                input_schema: tool.input_schema.clone(),
            })
            .collect(),
    })
}
