//! 出线投影：内核对象 → 线上对象。两边定义的分工与写法见 mod.rs。
//!
//! 入线方向在 inbound.rs，事件方向在 events.rs。

use wem_agent::agent::context::ContextView;
use wem_agent::agent::ledger::LedgerMessage;
use wem_agent::agent::question::Question;
use wem_agent::agent::sessions::session::{AgentView, SessionMetadata, SessionView};
use wem_agent::repo::session_repo::{HistoryEntry, HistoryPage};
use wem_protocol::settings::ContextPolicy;
use wem_protocol::wire::agent::audio::{ActiveBackend, AudioStatus, TranscribeSegment};
use wem_protocol::wire::agent::config::AgentConfig;
use wem_protocol::wire::agent::context::{
    CompactStatus, ContextEntry, ContextEntryStats, ContextRuntime, ContextSnapshot,
    ContextTokenUsage, ContextToolDefinition, ContextToolSet, ContextUsageSample,
};
use wem_protocol::wire::agent::event::{AgentRunState, QuestionOption, UserQuestion};
use wem_protocol::wire::agent::files::FileEntry;
use wem_protocol::wire::agent::kind::AgentKind;
use wem_protocol::wire::agent::pending::{PendingApprovalSnapshot, PendingQuestionSnapshot};
use wem_protocol::wire::agent::permission::{
    Behavior, DecisionReason, PermissionRule, PermissionSnapshot, RuleSource, RuleUpdate, RuleValue,
};
use wem_protocol::wire::agent::rewind::{RewindPoint, RewindPointKind};
use wem_protocol::wire::agent::run::{
    DeliveryMode, InboundSource, QueuedInput, RunEnded, RunOutcome,
};
use wem_protocol::wire::agent::session::{
    RosterEntry, SessionMetadataNotification, SessionRoster, SessionSnapshot, SessionSummary,
};
use wem_protocol::wire::agent::snapshot::AgentUsageSnapshot;
use wem_protocol::wire::agent::snapshot::{
    AgentHistoryEntry, AgentHistoryPage, AgentSnapshot, TaskOutputResult,
};
use wem_protocol::wire::agent::stats::StatsSnapshot;
use wem_protocol::wire::folder_info::FolderSummary;
use wem_protocol::wire::knowledge::{
    AssetsPutResult, Backlink, BlockLookup, BlockNode, DocTree, DocumentSnapshot, DocumentSummary,
    SearchHit,
};
use wem_protocol::{ContentBlock, Message, MessageKind, MessageSender, ToolArtifactRef};

// ─── 消息 ───────────────────────────────────────────────────────

/// 一条账本消息 → 线上消息。种类在两边各有一份，这里用内核那一份做 match，
/// 每一档走线上那一档自己的构造入口：种类与内容块的搭配仍由接口对象把关。
pub(crate) fn message_view(message: &LedgerMessage) -> Message {
    // 三个部件一次取齐（内核那边是穷尽解构：账本消息加字段时那边先编译不过）
    let (sender, kind, content) = message.parts();
    let sender = sender_view(sender);
    let blocks = content.iter().map(block_view).collect::<Vec<_>>();
    match kind {
        // 块式入口：正文与附件图片、思考与工具调用原样带走
        wem_agent::agent::ledger::MessageKind::User => Message::user_blocks(sender, blocks),
        wem_agent::agent::ledger::MessageKind::Assistant => {
            Message::assistant_blocks(sender, blocks)
        }
        wem_agent::agent::ledger::MessageKind::ToolResult => Message::tool_results(sender, blocks),
        // 文本类：这几档只装正文（账本侧构造纪律已核），正文拼回一段。环境与
        // hook 的发送者在接口对象里是固定的一份，照它自己的入口定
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

fn sender_view(sender: &wem_agent::agent::ledger::MessageSender) -> MessageSender {
    MessageSender::new(sender.as_str())
}

/// 种类级投影：八档一一对应。消息本体按档分支构造（见 message_view），
/// 分类统计与用量事件的分账走这里
pub(crate) fn kind_view(kind: wem_agent::agent::ledger::MessageKind) -> MessageKind {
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

/// 块级投影：五种块一一对应。工具结果里的子块与 artifact 引用递归翻。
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
            artifact: artifact.as_ref().map(artifact_view),
        },
        wem_agent_core::vocabulary::ContentBlock::Image { path } => {
            ContentBlock::Image { path: path.clone() }
        }
    }
}

fn artifact_view(artifact: &wem_agent_core::vocabulary::ToolArtifactRef) -> ToolArtifactRef {
    let wem_agent_core::vocabulary::ToolArtifactRef {
        path,
        original_bytes,
    } = artifact;
    ToolArtifactRef {
        path: path.clone(),
        original_bytes: *original_bytes,
    }
}

/// 文本类消息的正文：这几档只装正文块（账本侧构造纪律已核），多个正文块拼成
/// 一段。真碰上非正文块（老账本里的坏行）就留痕跳过——不为一行坏数据丢掉整条
/// 消息，也不静默把内容吞掉
fn text_of(blocks: &[ContentBlock]) -> String {
    let mut text = String::new();
    for block in blocks {
        match block {
            ContentBlock::Text { text: part } => text.push_str(part),
            other => tracing::warn!(block = ?other, "文本类消息里出现非正文块，已跳过"),
        }
    }
    text
}

// ─── 历史页 ─────────────────────────────────────────────────────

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

// ─── 成员快照与会话快照 ─────────────────────────────────────────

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
        // 续传只在订阅那一刻才知道：由订阅侧填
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

// ─── 名册、元数据与挂起交互 ─────────────────────────────────────

/// 登记条目 → 线上行：七个字段一一对应。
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

/// 名册 → 线上名册：主 agent、子 agent、后台任务三组行各自逐行翻。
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

/// 会话元数据 → 线上通知：名册翻过去，队列与工具面代际原样带走。
pub(crate) fn session_metadata_view(metadata: &SessionMetadata) -> SessionMetadataNotification {
    let SessionMetadata {
        session_id,
        roster,
        queued_inputs,
        tools_generation,
    } = metadata;
    SessionMetadataNotification {
        session_id: session_id.clone(),
        roster: roster_view(roster),
        queued_inputs: queued_inputs.iter().map(queued_input_view).collect(),
        tools_generation: *tools_generation,
    }
}

/// 挂起审批 → 线上快照：事实的六个字段一一对应。回执通道不在事实里，
/// 快照也不带它——协议层不该有往内核送决定的路子。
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

/// 挂起提问 → 线上快照：每问逐档翻，自动解决窗口原样带走。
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

/// 内核提问 → 线上提问：七个字段一一对应。事件流与挂起快照共用这一份。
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

// ─── 上下文 ─────────────────────────────────────────────────────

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
        // 分账只出线在 Usage 事件里：ContextSnapshot 的 tokens 是按项的占用
        by_kind: _,
        tools_over_budget,
        last_usage,
        recent_usage,
    } = usage;
    // 线上形状把 system 与工具声明也排成条目（界面按条目渲染）；它们在内核里是
    // 字段，恒在且固定在最前两位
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
        // 线上是「按项占用 + 总量 + 预算」一组：内核那边就是这一次的用量快照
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

/// 后台压缩状态 → 线上三档：一一对应。
pub(crate) fn compact_view(status: wem_agent::agent::context::CompactStatus) -> CompactStatus {
    match status {
        wem_agent::agent::context::CompactStatus::Idle => CompactStatus::Idle,
        wem_agent::agent::context::CompactStatus::Running => CompactStatus::Running,
        wem_agent::agent::context::CompactStatus::Pending => CompactStatus::Pending,
    }
}

/// 一次用量样本 → 线上样本：十一个字段一一对应。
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

/// 工具声明 → 线上条目（界面按它渲染「工具」那一行）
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

// ─── 统计、会话列表与任务输出 ───────────────────────────────────

/// 统计快照 → 线上快照：工具累计在线上是三元组（名, 调用数, 失败数）。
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

/// 会话摘要 → 线上摘要：五个字段一一对应。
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

/// 任务输出读取 → 线上形状。内核用 None 说「这次没读到内容」（首拉时来源
/// 还是空的），线上用 has_output 带同一件事：界面据此保持空态，不追加占位
pub(crate) fn task_output_view(output: Option<&str>) -> TaskOutputResult {
    TaskOutputResult {
        output: output.unwrap_or_default().to_string(),
        has_output: output.is_some(),
    }
}

// ─── 身份、配置与运行事实 ───────────────────────────────────────

/// 角色两档一一对应
pub(crate) fn agent_kind_view(kind: wem_agent::agent::AgentKind) -> AgentKind {
    match kind {
        wem_agent::agent::AgentKind::Main => AgentKind::Main,
        wem_agent::agent::AgentKind::Sub => AgentKind::Sub,
    }
}

/// 运行状态五档一一对应
pub(crate) fn run_state_view(state: wem_agent::agent::runtime::AgentRunState) -> AgentRunState {
    match state {
        wem_agent::agent::runtime::AgentRunState::Idle => AgentRunState::Idle,
        wem_agent::agent::runtime::AgentRunState::Running => AgentRunState::Running,
        wem_agent::agent::runtime::AgentRunState::WaitingForUser => AgentRunState::WaitingForUser,
        wem_agent::agent::runtime::AgentRunState::Settled => AgentRunState::Settled,
        wem_agent::agent::runtime::AgentRunState::Error => AgentRunState::Error,
    }
}

/// 一个 agent 的能力配置 → 线上配置：十一个字段一一对应
pub(crate) fn agent_config_view(config: &wem_agent::agent::config::AgentConfig) -> AgentConfig {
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

/// 上下文策略 → 线上策略：七个字段一一对应
pub(crate) fn context_policy_view(
    policy: &wem_agent::agent::context::ContextPolicy,
) -> ContextPolicy {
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

/// 一次 Run 的终态事实：三个字段一一对应
pub(crate) fn run_ended_view(run: &wem_agent::agent::ledger::RunEnded) -> RunEnded {
    let wem_agent::agent::ledger::RunEnded { outcome, error, at } = run;
    RunEnded {
        outcome: run_outcome_view(*outcome),
        error: error.clone(),
        at: at.clone(),
    }
}

/// 终态三档一一对应
pub(crate) fn run_outcome_view(outcome: wem_agent::agent::ledger::RunOutcome) -> RunOutcome {
    match outcome {
        wem_agent::agent::ledger::RunOutcome::Completed => RunOutcome::Completed,
        wem_agent::agent::ledger::RunOutcome::Cancelled => RunOutcome::Cancelled,
        wem_agent::agent::ledger::RunOutcome::Failed => RunOutcome::Failed,
    }
}

/// 排队输入 → 线上条目：档位在线上是那两个字符串（接口形状的约定），内核用枚举
pub(crate) fn queued_input_view(input: &wem_agent::agent::inbox::QueuedInput) -> QueuedInput {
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

/// 投递档位两档一一对应
pub(crate) fn delivery_mode_view(timing: wem_agent::agent::inbox::DeliveryTiming) -> DeliveryMode {
    match timing {
        wem_agent::agent::inbox::DeliveryTiming::NextStep => DeliveryMode::Steer,
        wem_agent::agent::inbox::DeliveryTiming::NextTurn => DeliveryMode::FollowUp,
    }
}

/// 入站来源六档一一对应
pub(crate) fn inbound_source_view(
    source: &wem_agent::agent::inbox::InboundSource,
) -> InboundSource {
    match source {
        wem_agent::agent::inbox::InboundSource::User => InboundSource::User,
        wem_agent::agent::inbox::InboundSource::Task { id } => {
            InboundSource::Task { id: id.clone() }
        }
        wem_agent::agent::inbox::InboundSource::TaskProgress { id } => {
            InboundSource::TaskProgress { id: id.clone() }
        }
        wem_agent::agent::inbox::InboundSource::SubAgent { id, name } => InboundSource::SubAgent {
            id: id.clone(),
            name: name.clone(),
        },
        wem_agent::agent::inbox::InboundSource::Timer => InboundSource::Timer,
        wem_agent::agent::inbox::InboundSource::System => InboundSource::System,
    }
}

/// 用量观测 → 线上快照：只出六个数。分账与采样历史在 ContextSnapshot 与
/// Usage 事件里各有一份归属，快照不带它们
pub(crate) fn usage_view(samples: &wem_agent::agent::context::UsageSamples) -> AgentUsageSnapshot {
    AgentUsageSnapshot {
        input_tokens: samples.last_usage.input_tokens,
        output_tokens: samples.last_usage.output_tokens,
        cached_input_tokens: samples.last_usage.cached_input_tokens,
        cache_creation_input_tokens: samples.last_usage.cache_creation_input_tokens,
        context_used: samples.used,
        context_max: samples.max,
    }
}

// ─── 权限 ───────────────────────────────────────────────────────

/// 权限快照：免打扰开关 + 规则列表，逐条翻
pub(crate) fn permission_snapshot_view(
    snapshot: &wem_agent::agent::permission::PermissionSnapshot,
) -> PermissionSnapshot {
    let wem_agent::agent::permission::PermissionSnapshot { bypass, rules } = snapshot;
    PermissionSnapshot {
        bypass: *bypass,
        rules: rules.iter().map(permission_rule_view).collect(),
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

/// 决策原因四档一一对应
pub(crate) fn decision_reason_view(
    reason: &wem_agent::agent::permission::DecisionReason,
) -> DecisionReason {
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

/// 规则变更两档一一对应
pub(crate) fn rule_update_view(update: &wem_agent::agent::permission::RuleUpdate) -> RuleUpdate {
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

// ─── 工作目录内容、回退点与文件夹 ───────────────────────────────

/// 语音后端状态 → 线上形状：生效后端逐档翻，本地就绪原样带走
pub(crate) fn audio_status_view(status: &wem_agent::audio::AudioStatus) -> AudioStatus {
    AudioStatus {
        active: status.active.as_ref().map(|active| ActiveBackend {
            id: active.id.clone(),
            wire: match active.wire {
                wem_agent::audio::AudioBackend::Openai => {
                    wem_protocol::settings::AudioBackend::Openai
                }
                wem_agent::audio::AudioBackend::Local => {
                    wem_protocol::settings::AudioBackend::Local
                }
            },
        }),
        local_ready: status.local_ready,
        local_model: status.local_model.clone(),
    }
}

/// 转写分段 → 线上段：两个字段一一对应
pub(crate) fn transcribe_segment_view(
    segment: &wem_agent::audio::TranscribeSegment,
) -> TranscribeSegment {
    let wem_agent::audio::TranscribeSegment { speaker, text } = segment;
    TranscribeSegment {
        speaker: *speaker,
        text: text.clone(),
    }
}

/// 目录里的一项：四个字段一一对应
pub(crate) fn file_entry_view(entry: &wem_agent::agent::sessions::FileEntry) -> FileEntry {
    let wem_agent::agent::sessions::FileEntry {
        name,
        path,
        is_directory,
        is_file,
    } = entry;
    FileEntry {
        name: name.clone(),
        path: path.clone(),
        is_directory: *is_directory,
        is_file: *is_file,
    }
}

/// 回退点：六个字段一一对应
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

/// 文件夹汇总行：三个字段一一对应
pub(crate) fn folder_summary_view(
    summary: &wem_agent::repo::session_repo::FolderSummary,
) -> FolderSummary {
    let wem_agent::repo::session_repo::FolderSummary {
        folder,
        session_count,
        last_active,
    } = summary;
    FolderSummary {
        folder: folder.clone(),
        session_count: *session_count,
        last_active: last_active.clone(),
    }
}

// ─── 知识库：文档与块树 ─────────────────────────────────────────
//
// 知识库交回的都是它自己那一份（工作空间和用例返回的是自有值），这里直接收下，
// 不用为整棵树复制一遍。

/// 一篇文档的块树 → 线上的树，连子块一层层搬。
pub(crate) fn doc_tree_view(tree: wem_knowledge::tree::DocTree) -> DocTree {
    let wem_knowledge::tree::DocTree {
        id,
        title,
        props,
        children,
    } = tree;
    DocTree {
        id,
        // 根的类型是文件格式里的常数，不是树里的数据
        block_type: wem_knowledge::tree::DocTree::KIND.to_string(),
        title,
        props,
        children: children.into_iter().map(block_node_view).collect(),
    }
}

/// 一个块 → 线上的块：五个字段一一对应，子块跟着走
pub(crate) fn block_node_view(node: wem_knowledge::tree::BlockNode) -> BlockNode {
    let wem_knowledge::tree::BlockNode {
        id,
        block_type,
        content,
        reference,
        props,
        children,
    } = node;
    BlockNode {
        id,
        block_type,
        content,
        reference,
        props,
        children: children.into_iter().map(block_node_view).collect(),
    }
}

/// 打开或改完一篇文档的结果 → 线上的快照：树和版本号
pub(crate) fn document_snapshot_view(
    snapshot: wem_knowledge::workspace::DocumentSnapshot,
) -> DocumentSnapshot {
    let wem_knowledge::workspace::DocumentSnapshot { document, version } = snapshot;
    DocumentSnapshot {
        document: doc_tree_view(document),
        version,
    }
}

/// 索引里的一行 → 文档清单里的一篇。文件夹是路径去掉文件名那一段；条目哈希、时间、
/// 大小是索引自己记账用的，线上不带。
pub(crate) fn document_summary_view(doc: wem_knowledge::index::DocEntry) -> DocumentSummary {
    let wem_knowledge::index::DocEntry {
        doc_id,
        path,
        title,
        entry_hash: _,
        mtime_ms: _,
        size: _,
    } = doc;
    let folder = path.rsplit_once('/').map(|(folder, _)| folder);
    DocumentSummary {
        doc_id,
        title,
        folder: folder.unwrap_or_default().to_string(),
    }
}

/// 一条检索命中 → 线上的命中：三个字段一一对应
pub(crate) fn search_hit_view(hit: wem_knowledge::index::SearchHit) -> SearchHit {
    let wem_knowledge::index::SearchHit {
        block_id,
        doc_id,
        body,
    } = hit;
    SearchHit {
        block_id,
        doc_id,
        body,
    }
}

/// 一条反链 → 线上的反链：四个字段一一对应
pub(crate) fn backlink_view(link: wem_knowledge::index::Backlink) -> Backlink {
    let wem_knowledge::index::Backlink {
        block_id,
        doc_id,
        doc_title,
        body,
    } = link;
    Backlink {
        block_id,
        doc_id,
        doc_title,
        body,
    }
}

/// 取块的一项 → 线上的一项：找不到的块是 None，线上就是 null
pub(crate) fn block_lookup_view(entry: wem_knowledge::workspace::BlockLookup) -> BlockLookup {
    let wem_knowledge::workspace::BlockLookup {
        block_id,
        doc_id,
        doc_title,
        block,
    } = entry;
    BlockLookup {
        block_id,
        doc_id,
        doc_title,
        block: block.map(block_node_view),
    }
}

/// 放进资源的结果 → 线上的形状：这一版的快照和资源 ID
pub(crate) fn assets_put_result_view(
    put: wem_knowledge::workspace::AssetsPutResult,
) -> AssetsPutResult {
    let wem_knowledge::workspace::AssetsPutResult { snapshot, asset_id } = put;
    AssetsPutResult {
        snapshot: document_snapshot_view(snapshot),
        asset_id,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use wem_agent::agent::ledger::{LedgerMessage, MessageSender};
    use wem_agent_core::vocabulary::{ContentBlock, ToolArtifactRef};

    /// 五种块、八种种类各自翻成线上形状：断言的是整条 JSON（字段名与结构），
    /// 哪天真把线上字段改了，这条先红
    #[test]
    fn message_view_carries_every_block_and_kind_to_the_wire() {
        let cases = vec![
            (
                LedgerMessage::user_blocks(
                    MessageSender::agent("main"),
                    vec![
                        ContentBlock::Text {
                            text: "看图".into(),
                        },
                        ContentBlock::Image {
                            path: "uploads/a.png".into(),
                        },
                    ],
                ),
                json!({
                    "sender": "agent:main",
                    "kind": "user",
                    "content": [
                        { "type": "text", "text": "看图" },
                        { "type": "image", "path": "uploads/a.png" },
                    ],
                }),
            ),
            (
                LedgerMessage::assistant_blocks(
                    MessageSender::new(MessageSender::ASSISTANT),
                    vec![
                        ContentBlock::Thinking {
                            text: "先读文件".into(),
                            signature: Some("sig".into()),
                        },
                        ContentBlock::Text {
                            text: "读一下".into(),
                        },
                        ContentBlock::ToolUse {
                            id: "call-1".into(),
                            name: "read_file".into(),
                            input: json!({ "path": "a.rs" }),
                        },
                    ],
                ),
                json!({
                    "sender": "assistant",
                    "kind": "assistant",
                    "content": [
                        { "type": "thinking", "text": "先读文件", "signature": "sig" },
                        { "type": "text", "text": "读一下" },
                        {
                            "type": "tool_use",
                            "id": "call-1",
                            "name": "read_file",
                            "input": { "path": "a.rs" },
                        },
                    ],
                }),
            ),
            (
                LedgerMessage::tool_results(
                    MessageSender::tool("shell"),
                    vec![ContentBlock::ToolResult {
                        tool_use_id: "call-1".into(),
                        content: vec![ContentBlock::Text { text: "ok".into() }],
                        is_error: false,
                        artifact: Some(ToolArtifactRef {
                            path: "out.log".into(),
                            original_bytes: 9,
                        }),
                    }],
                ),
                json!({
                    "sender": "tool:shell",
                    "kind": "tool_result",
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "call-1",
                        "content": [{ "type": "text", "text": "ok" }],
                        "is_error": false,
                        "artifact": { "path": "out.log", "original_bytes": 9 },
                    }],
                }),
            ),
            (
                LedgerMessage::environment("cwd 变了"),
                json!({
                    "sender": "environment",
                    "kind": "environment",
                    "content": [{ "type": "text", "text": "cwd 变了" }],
                }),
            ),
            (
                LedgerMessage::hook("钩子的说明"),
                json!({
                    "sender": "hook",
                    "kind": "hook",
                    "content": [{ "type": "text", "text": "钩子的说明" }],
                }),
            ),
            (
                LedgerMessage::compact(MessageSender::new(MessageSender::SYSTEM), "摘要"),
                json!({
                    "sender": "system",
                    "kind": "compact",
                    "content": [{ "type": "text", "text": "摘要" }],
                }),
            ),
            (
                LedgerMessage::sub_agent(MessageSender::agent("sub-1"), "干完了"),
                json!({
                    "sender": "agent:sub-1",
                    "kind": "sub_agent",
                    "content": [{ "type": "text", "text": "干完了" }],
                }),
            ),
            (
                LedgerMessage::notice(MessageSender::source("shell"), "命令结束"),
                json!({
                    "sender": "source:shell",
                    "kind": "notice",
                    "content": [{ "type": "text", "text": "命令结束" }],
                }),
            ),
        ];

        for (message, expected) in cases {
            let mut value = serde_json::to_value(super::message_view(&message)).expect("可序列化");
            // 时间戳是出线那一刻的钟：先确认它确实出线（字段名固定），值不比
            let created_at = value
                .as_object_mut()
                .expect("线上消息是个对象")
                .remove("created_at_ms")
                .expect("线上消息必须带时间戳");
            assert!(
                created_at.as_i64().is_some_and(|ms| ms > 0),
                "时间戳应为毫秒整数: {created_at}"
            );
            assert_eq!(value, expected, "投影结果与线上形状不一致: {message:?}");
        }
    }
}
