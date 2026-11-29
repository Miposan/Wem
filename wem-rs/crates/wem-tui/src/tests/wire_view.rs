//! 线上对象的投影（测试替身专用）
//!
//! MemoryDaemon 扮演的是 daemon 的角色：内核给的是账本消息与内核侧读模型，
//! 客户端要的是线上形状。正式实现里这一步在 wem-daemon/src/api/wire/projection.rs；
//! 那里属于服务端进程，TUI 不依赖它，所以替身自己翻一遍——两处形状必须一致，
//! 改了线上字段两处都要跟着改。

use wem_agent::agent::context::ContextView;
use wem_agent::agent::ledger::LedgerMessage;
use wem_agent::agent::question::Question;
use wem_agent::agent::sessions::history::{HistoryEntry, HistoryPage};
use wem_agent::agent::sessions::session::{AgentView, SessionView};
use wem_protocol::wire::agent::context::{
    CompactStatus, ContextEntry, ContextEntryStats, ContextRuntime, ContextSnapshot,
    ContextTokenUsage, ContextToolDefinition, ContextToolSet, ContextUsageSample,
};
use wem_protocol::wire::agent::event::{QuestionOption, UserQuestion};
use wem_protocol::wire::agent::pending::{PendingApprovalSnapshot, PendingQuestionSnapshot};
use wem_protocol::wire::agent::session::{
    RosterEntry, SessionRoster, SessionSnapshot, SessionSummary,
};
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

fn block_view(block: &wem_provider::ContentBlock) -> ContentBlock {
    match block {
        wem_provider::ContentBlock::Text { text } => ContentBlock::Text { text: text.clone() },
        wem_provider::ContentBlock::Thinking { text, signature } => ContentBlock::Thinking {
            text: text.clone(),
            signature: signature.clone(),
        },
        wem_provider::ContentBlock::ToolUse { id, name, input } => ContentBlock::ToolUse {
            id: id.clone(),
            name: name.clone(),
            input: input.clone(),
        },
        wem_provider::ContentBlock::ToolResult {
            tool_use_id,
            content,
            is_error,
            artifact,
        } => ContentBlock::ToolResult {
            tool_use_id: tool_use_id.clone(),
            content: content.iter().map(block_view).collect(),
            is_error: *is_error,
            artifact: artifact.as_ref().map(|artifact| {
                let wem_provider::ToolArtifactRef {
                    path,
                    original_bytes,
                } = artifact;
                ToolArtifactRef {
                    path: path.clone(),
                    original_bytes: *original_bytes,
                }
            }),
        },
        wem_provider::ContentBlock::Image { path } => ContentBlock::Image { path: path.clone() },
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
            run: run.clone(),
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
        kind: *kind,
        parent: parent.clone(),
        name: name.clone(),
        summary: summary.clone(),
        run_state: *run_state,
        config: config.clone(),
        history: history_page_view(history),
        stream_epoch: stream_epoch.clone(),
        last_seq: *last_seq,
        resumed_from: None,
        pending_approval: pending_approval.as_ref().map(approval_view),
        pending_question: pending_question.as_ref().map(question_request_view),
        usage: *usage,
        last_run: last_run.clone(),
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
        queued_inputs: queued_inputs.clone(),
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
        reason: reason.clone(),
        suggestions: suggestions.clone(),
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
        entries,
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
    ContextSnapshot {
        session_id: session_id.to_string(),
        agent_id: agent_id.to_string(),
        model: model.clone(),
        entries: entries.iter().map(context_entry_view).collect(),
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

pub(crate) fn stats_view(snapshot: &wem_agent::agent::stats::StatsSnapshot) -> StatsSnapshot {
    let wem_agent::agent::stats::StatsSnapshot {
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
    summary: &wem_agent::agent::sessions::SessionSummary,
) -> SessionSummary {
    let wem_agent::agent::sessions::SessionSummary {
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

fn context_entry_view(entry: &wem_agent::agent::context::ContextEntry) -> ContextEntry {
    match entry {
        wem_agent::agent::context::ContextEntry::System(content) => {
            ContextEntry::System(content.clone())
        }
        wem_agent::agent::context::ContextEntry::ToolSet(tool_set) => {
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
