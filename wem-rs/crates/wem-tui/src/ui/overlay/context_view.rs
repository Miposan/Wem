//! 下一次 Step 上下文的全屏观察页。
//!
//! 左侧按时间顺序展示当前窗口里的 Message，右侧固定展示同一快照的汇总。
//! 页面首次打开时对齐最新消息；滚动后不再自动跟尾。

use std::collections::HashMap;

use chrono::{DateTime, Local, Utc};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};
use unicode_width::UnicodeWidthStr;

use wem_primitives::ContentBlock;
use wem_protocol::wire::agent::context::{
    CompactStatus, ContextEntry, ContextSnapshot, ContextTokenUsage,
};
use wem_protocol::wire::agent::message::{Message, MessageKind};

use crate::app::root::env::{CONTEXT_CRIT_PCT, CONTEXT_WARN_PCT};
use crate::app::{ContextSection, ContextViewState};

use crate::ui::base::text;
use crate::ui::base::theme;
use crate::ui::shell::hints;

pub fn render(f: &mut Frame, state: &mut ContextViewState) {
    let area = f.area();
    f.render_widget(Clear, area);
    let Some(snapshot) = state.snapshot.take() else {
        return;
    };

    if area.width < 20 || area.height < 7 {
        state.snapshot = Some(snapshot);
        return;
    }
    let [header, tabs, body, rule, hints] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(area);
    render_header(f, header, &snapshot);
    render_tabs(f, tabs, state.section);
    if area.width >= 96 {
        let [messages, summary] =
            Layout::horizontal([Constraint::Min(48), Constraint::Length(34)]).areas(body);
        render_component(f, messages, &snapshot, state);
        render_summary(f, summary, &snapshot);
    } else if body.height >= 10 {
        let [summary, content] =
            Layout::vertical([Constraint::Length(3), Constraint::Min(5)]).areas(body);
        render_narrow_summary(f, summary, &snapshot);
        render_component(f, content, &snapshot, state);
    } else {
        render_component(f, body, &snapshot, state);
    }
    render_footer(f, rule, hints, state);
    state.snapshot = Some(snapshot);
}

fn render_header(f: &mut Frame, area: Rect, snapshot: &ContextSnapshot) {
    let identity = format!(
        " 上下文  ·  下一次 Step  ·  {}  ·  {} ",
        snapshot.agent_id, snapshot.model
    );
    let identity = text::truncate_width(&identity, area.width as usize);
    let remaining = (area.width as usize).saturating_sub(UnicodeWidthStr::width(identity.as_str()));
    let line = Line::from(vec![
        Span::styled(
            identity,
            Style::default()
                .fg(theme::text())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {} ", "─".repeat(remaining.saturating_sub(2))),
            // 分区分隔线要看得见：border 深灰在暗底上几乎不可见
            Style::default().fg(theme::inactive()),
        ),
    ]);
    f.render_widget(Paragraph::new(line), area);
}

fn render_component(
    f: &mut Frame,
    area: Rect,
    snapshot: &ContextSnapshot,
    state: &mut ContextViewState,
) {
    if area.height == 0 {
        return;
    }
    match state.section {
        ContextSection::Messages => render_messages(f, area, snapshot, state),
        ContextSection::Environment => render_environment(f, area, snapshot, state),
    }
}

fn render_tabs(f: &mut Frame, area: Rect, active: ContextSection) {
    let tab = |value: ContextSection, key: &str, label: &str| {
        let selected = value == active;
        Span::styled(
            format!("  {} {key} {label}", if selected { "▸" } else { " " }),
            if selected {
                Style::default()
                    .fg(theme::accent())
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
            } else {
                Style::default().fg(theme::inactive())
            },
        )
    };
    f.render_widget(
        Paragraph::new(Line::from(vec![
            tab(ContextSection::Environment, "1", "Environment"),
            Span::raw("    "),
            tab(ContextSection::Messages, "2", "Messages"),
        ])),
        area,
    );
}

fn render_messages(
    f: &mut Frame,
    area: Rect,
    snapshot: &ContextSnapshot,
    state: &mut ContextViewState,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let width = area.width.saturating_sub(2) as usize;
    let tool_names = collect_tool_names(snapshot);
    let messages = snapshot.entries.iter().filter_map(|entry| match entry {
        ContextEntry::Message(message) => Some(message),
        _ => None,
    });
    let mut lines = Vec::with_capacity(snapshot.stats.message_count.saturating_mul(2));
    for (index, message) in messages.enumerate() {
        let [header, preview] = message_lines(index, message, width, &tool_names);
        lines.extend([header, preview]);
    }
    if lines.is_empty() {
        lines.push(Line::from(Span::styled(
            "  （下一次 Step 没有消息）",
            Style::default().fg(theme::subtle()),
        )));
    }

    state.sync_viewport(lines.len(), area.height as usize);
    let scroll = state.scroll.min(u16::MAX as usize) as u16;
    f.render_widget(Paragraph::new(lines).scroll((scroll, 0)), area);
}

fn render_environment(
    f: &mut Frame,
    area: Rect,
    snapshot: &ContextSnapshot,
    state: &mut ContextViewState,
) {
    let width = area.width.saturating_sub(2) as usize;
    let tool_names = collect_tool_names(snapshot);
    let mut lines = Vec::new();
    for entry in &snapshot.entries {
        match entry {
            ContextEntry::System(content) => {
                push_environment_heading(&mut lines, "SYSTEM", None);
                push_text(&mut lines, content, width);
                lines.push(Line::raw(""));
            }
            ContextEntry::ToolSet(tool_set) => {
                push_environment_heading(
                    &mut lines,
                    "TOOL SET",
                    Some(&format!(
                        "{} tools · generation {}",
                        tool_set.tools.len(),
                        tool_set.generation
                    )),
                );
                for tool in &tool_set.tools {
                    lines.push(Line::from(Span::styled(
                        format!("    {}", tool.name),
                        Style::default()
                            .fg(theme::accent())
                            .add_modifier(Modifier::BOLD),
                    )));
                    push_text(&mut lines, &tool.description, width.saturating_sub(4));
                    let schema = serde_json::to_string(&tool.input_schema).unwrap_or_default();
                    push_text(
                        &mut lines,
                        &format!("schema {schema}"),
                        width.saturating_sub(4),
                    );
                    lines.push(Line::raw(""));
                }
            }
            ContextEntry::Runtime(runtime) => {
                push_environment_heading(
                    &mut lines,
                    "RUNTIME",
                    Some(if runtime.initial {
                        "baseline"
                    } else {
                        "update"
                    }),
                );
                push_text(&mut lines, &runtime.content, width);
                lines.push(Line::raw(""));
            }
            ContextEntry::Hook(message) => {
                push_environment_heading(&mut lines, "HOOK", Some(&message.sender().to_string()));
                let preview = content_summary(message, width.saturating_sub(4), &tool_names);
                push_text(&mut lines, &preview, width.saturating_sub(4));
                lines.push(Line::raw(""));
            }
            ContextEntry::Message(_) => {}
        }
    }
    if lines.is_empty() {
        lines.push(Line::from(Span::styled(
            "  （下一次 Step 没有环境信息）",
            Style::default().fg(theme::subtle()),
        )));
    }
    state.sync_viewport(lines.len(), area.height as usize);
    let scroll = state.scroll.min(u16::MAX as usize) as u16;
    f.render_widget(Paragraph::new(lines).scroll((scroll, 0)), area);
}

fn push_environment_heading(lines: &mut Vec<Line<'static>>, title: &str, meta: Option<&str>) {
    let mut spans = vec![Span::styled(
        format!("  {title}"),
        Style::default()
            .fg(theme::accent())
            .add_modifier(Modifier::BOLD),
    )];
    if let Some(meta) = meta {
        spans.push(Span::styled(
            format!("  {meta}"),
            Style::default().fg(theme::subtle()),
        ));
    }
    lines.push(Line::from(spans));
}

fn push_text(lines: &mut Vec<Line<'static>>, text: &str, width: usize) {
    for line in text.lines() {
        lines.extend(crate::ui::base::layout::wrap_line(
            &Line::from(Span::styled(
                format!("    {line}"),
                Style::default().fg(theme::text()),
            )),
            width.saturating_add(4),
        ));
    }
}

fn message_lines(
    index: usize,
    message: &Message,
    width: usize,
    tool_names: &HashMap<String, String>,
) -> [Line<'static>; 2] {
    let time = format_timestamp(message.created_at_ms());
    let sender_width = width.saturating_sub(25).clamp(10, 22);
    let (identity, detail) = message_identity(message);
    let mut header = vec![
        Span::styled(
            format!("  #{:04}  ", index + 1),
            Style::default().fg(theme::subtle()),
        ),
        Span::styled(format!("{time}  "), Style::default().fg(theme::inactive())),
        Span::styled(
            text::truncate_width(&identity, sender_width),
            Style::default().fg(theme::accent()),
        ),
    ];
    if let Some(detail) = detail {
        header.push(Span::styled(
            format!(" · {detail}"),
            kind_style(message.kind()),
        ));
    }
    let summary = content_summary(message, width.saturating_sub(8), tool_names);
    let preview = Line::from(vec![
        Span::raw("        "),
        Span::styled(
            text::truncate_width(&summary, width.saturating_sub(8)),
            Style::default().fg(theme::text()),
        ),
    ]);
    [Line::from(header), preview]
}

fn message_identity(message: &Message) -> (String, Option<&'static str>) {
    match (message.sender().as_str(), message.kind()) {
        ("user", MessageKind::User) => ("user".into(), None),
        ("assistant", MessageKind::Assistant)
            if message
                .content()
                .iter()
                .any(|block| matches!(block, ContentBlock::ToolUse { .. })) =>
        {
            ("assistant".into(), Some("tool call"))
        }
        ("assistant", MessageKind::Assistant) => ("assistant".into(), None),
        ("tool", MessageKind::ToolResult) => ("tool result".into(), None),
        ("environment", MessageKind::Environment) => ("environment".into(), None),
        ("hook", MessageKind::Hook) => ("hook".into(), None),
        ("system", MessageKind::Notice) => ("system".into(), None),
        ("system", MessageKind::Compact) => ("compact summary".into(), None),
        (sender, kind) => (sender.to_string(), Some(kind_label(kind))),
    }
}

fn kind_label(kind: MessageKind) -> &'static str {
    match kind {
        MessageKind::User => "user",
        MessageKind::Assistant => "assistant",
        MessageKind::ToolResult => "tool result",
        MessageKind::Environment => "environment",
        MessageKind::Hook => "hook",
        MessageKind::Compact => "compact",
        MessageKind::SubAgent => "sub-agent",
        MessageKind::Notice => "notice",
    }
}

fn content_summary(
    message: &Message,
    max_width: usize,
    tool_names: &HashMap<String, String>,
) -> String {
    #[derive(PartialEq, Eq, PartialOrd, Ord)]
    enum PreviewPriority {
        Action,
        Content,
        Context,
    }

    let mut blocks = message.content().iter().collect::<Vec<_>>();
    blocks.sort_by_key(|block| match block {
        ContentBlock::ToolUse { .. } | ContentBlock::ToolResult { .. } => PreviewPriority::Action,
        ContentBlock::Text { .. } => PreviewPriority::Content,
        ContentBlock::Thinking { .. } | ContentBlock::Image { .. } => PreviewPriority::Context,
    });
    let mut parts = Vec::new();
    for block in blocks {
        let part = match block {
            ContentBlock::Text { text: value } => normalize_preview(value, max_width),
            ContentBlock::Thinking { text: value, .. } => {
                format!(
                    "thinking · {}",
                    normalize_preview(value, max_width.saturating_sub(11))
                )
            }
            ContentBlock::ToolUse { name, input, .. } => {
                let args = normalize_preview(&input.to_string(), max_width.saturating_sub(12));
                if args == "{}" {
                    name.clone()
                } else {
                    format!("{name}  {args}")
                }
            }
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
                artifact,
            } => {
                let name = tool_names
                    .get(tool_use_id)
                    .map(String::as_str)
                    .unwrap_or("tool");
                let mut body = tool_result_body(content, max_width.saturating_sub(16));
                if let Some(artifact) = artifact {
                    body = format!("{} · {body}", artifact.model_reference());
                }
                let status = if *is_error { "error · " } else { "" };
                format!("{status}{name} · {body}")
            }
            ContentBlock::Image { path } => format!("image · {path}"),
        };
        if !part.is_empty() {
            parts.push(part);
        }
    }
    if parts.is_empty() {
        "(empty)".into()
    } else {
        parts.join("  │  ")
    }
}

fn collect_tool_names(snapshot: &ContextSnapshot) -> HashMap<String, String> {
    let mut names = HashMap::new();
    for message in snapshot.entries.iter().filter_map(|entry| match entry {
        ContextEntry::Message(message) | ContextEntry::Hook(message) => Some(message),
        _ => None,
    }) {
        for block in message.content() {
            if let ContentBlock::ToolUse { id, name, .. } = block {
                names.insert(id.clone(), name.clone());
            }
        }
    }
    names
}

fn tool_result_body(content: &[ContentBlock], max_width: usize) -> String {
    let mut parts = Vec::new();
    for block in content {
        match block {
            ContentBlock::Text { text } => {
                let text = normalize_preview(text, max_width);
                if !text.is_empty() {
                    parts.push(text);
                }
            }
            ContentBlock::Image { path } => {
                let name = std::path::Path::new(path)
                    .file_name()
                    .and_then(|value| value.to_str())
                    .unwrap_or(path);
                parts.push(format!("image {name}"));
            }
            _ => {}
        }
    }
    if parts.is_empty() {
        "(empty)".into()
    } else {
        parts.join(" │ ")
    }
}

fn normalize_preview(value: &str, max_width: usize) -> String {
    // 工具结果可能有几十万字符；只扫描展示所需的一小段，避免每次绘制都
    // 规范化整份正文。宽字符最多保留 4 个字符/显示列，足够后续按列数截断。
    let bounded = value
        .chars()
        .take(max_width.saturating_mul(4).clamp(64, 1024))
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    text::truncate_width(&bounded, max_width)
}

fn render_summary(f: &mut Frame, area: Rect, snapshot: &ContextSnapshot) {
    if area.width < 12 || area.height < 3 {
        return;
    }
    let block = Block::default()
        .borders(Borders::LEFT)
        .border_style(Style::default().fg(theme::border()));
    let inner = block.inner(area);
    f.render_widget(block, area);
    let width = area.width.saturating_sub(3);
    f.render_widget(Paragraph::new(summary_lines(width, snapshot)), inner);
}

fn render_narrow_summary(f: &mut Frame, area: Rect, snapshot: &ContextSnapshot) {
    if area.width < 12 || area.height < 2 {
        return;
    }
    let width = area.width.saturating_sub(2) as usize;
    let kinds = distribution(&snapshot.stats.message_by_kind, width);
    let custom_senders = custom_sender_distribution(snapshot, width);
    let compact = if snapshot.compact == CompactStatus::Idle {
        String::new()
    } else {
        format!(" · {}", compact_label(snapshot.compact))
    };
    let mut first = compact_line(&snapshot.tokens, 28);
    first.spans.push(Span::styled(
        format!(
            "  {} / {} · env {} · msg {}{}",
            format_tokens(snapshot.tokens.total),
            format_tokens(snapshot.tokens.budget),
            snapshot.stats.environment_count,
            snapshot.stats.message_count,
            compact
        ),
        Style::default().fg(theme::subtle()),
    ));
    let third = if custom_senders.is_empty() {
        format!(" 类别   {kinds}")
    } else {
        format!(" 类别   {kinds} · 来源 {custom_senders}")
    };
    let lines = vec![
        first,
        Line::from(Span::styled(
            text::truncate_width(
                &format!(
                    " env sys {} · tools {} · runtime {} · hooks {} · msg {}",
                    format_tokens(snapshot.tokens.system),
                    format_tokens(snapshot.tokens.tools),
                    format_tokens(snapshot.tokens.runtime),
                    format_tokens(snapshot.tokens.hooks),
                    format_tokens(snapshot.tokens.messages)
                ),
                width,
            ),
            Style::default().fg(theme::subtle()),
        )),
        Line::from(Span::styled(
            text::truncate_width(&third, width),
            Style::default().fg(theme::subtle()),
        )),
    ];
    f.render_widget(Paragraph::new(lines), area);
}

fn summary_lines(width: u16, snapshot: &ContextSnapshot) -> Vec<Line<'static>> {
    let width = width as usize;
    let text_style = Style::default().fg(theme::text());
    let mut lines = vec![
        summary_heading("TOKEN 用量"),
        compact_line(&snapshot.tokens, width),
        token_usage_line(&snapshot.tokens),
    ];
    lines.extend(token_component_lines(&snapshot.tokens));
    if !snapshot.recent_usage.is_empty() {
        lines.push(Line::raw(""));
        lines.push(summary_heading("最近调用"));
        let start = snapshot.recent_usage.len().saturating_sub(8);
        for (offset, sample) in snapshot.recent_usage[start..].iter().rev().enumerate() {
            lines.push(Line::from(Span::styled(
                text::truncate_width(
                    &format!(
                        "  #{} in {} · out {} · cache read {} · cache write {}",
                        snapshot.recent_usage.len() - offset,
                        format_tokens(sample.input_tokens),
                        format_tokens(sample.output_tokens),
                        format_tokens(sample.cached_input_tokens),
                        format_tokens(sample.cache_creation_input_tokens),
                    ),
                    width,
                ),
                Style::default().fg(theme::subtle()),
            )));
        }
    }
    lines.extend([
        Line::raw(""),
        Line::from(Span::styled(
            format!(
                "  {} 条消息 · {}",
                snapshot.stats.message_count,
                compact_label(snapshot.compact)
            ),
            compact_style(snapshot.compact),
        )),
        Line::from(Span::styled(
            format!("  {} 条环境项", snapshot.stats.environment_count),
            Style::default().fg(theme::subtle()),
        )),
        Line::raw(""),
        summary_heading("消息类别"),
    ]);
    let max_count = snapshot
        .stats
        .message_by_kind
        .iter()
        .map(|(_, count)| *count)
        .max()
        .unwrap_or(1);
    for (kind, count) in &snapshot.stats.message_by_kind {
        let label_width = width.saturating_sub(10).clamp(8, 16);
        let bar_width = if width >= 26 {
            width.saturating_sub(label_width + 7).min(10)
        } else {
            0
        };
        lines.push(Line::from(vec![
            Span::styled(
                format!(
                    "  {}",
                    text::pad_to_width(
                        &text::truncate_width(kind_label(*kind), label_width),
                        label_width
                    )
                ),
                kind_style(*kind),
            ),
            Span::styled(format!(" {count:>4}"), text_style),
            Span::styled(
                format!("  {}", mini_bar(*count, max_count, bar_width)),
                kind_style(*kind),
            ),
        ]));
    }
    lines.push(Line::raw(""));
    let custom: Vec<String> = snapshot
        .stats
        .message_by_sender
        .iter()
        .filter(|(sender, _)| !is_default_sender(sender))
        .take(6)
        .map(|(sender, count)| format!("{sender} {count}"))
        .collect();
    if !custom.is_empty() {
        lines.push(summary_heading("其他来源"));
        for sender in custom {
            lines.push(Line::from(Span::styled(
                format!(
                    "  {}",
                    text::truncate_width(&sender, width.saturating_sub(2))
                ),
                Style::default().fg(theme::inactive()),
            )));
        }
    }
    lines
}

fn summary_heading(label: &str) -> Line<'static> {
    Line::from(Span::styled(
        format!("  {label}"),
        Style::default()
            .fg(theme::subtle())
            .add_modifier(Modifier::BOLD),
    ))
}

fn compact_line(tokens: &ContextTokenUsage, width: usize) -> Line<'static> {
    // 占用率取自本快照的 token 数（不是 EnvInfo 的实时窗口），但阈值与状态栏
    // 芯片同一组——同一会话在两处不会一个黄一个红
    let percent = tokens
        .total
        .saturating_mul(100)
        .checked_div(tokens.budget)
        .unwrap_or(0);
    let bar_width = width.saturating_sub(7).clamp(8, 22);
    let filled = (percent as usize * bar_width / 100).min(bar_width);
    let bar_style = Style::default().fg(if percent >= CONTEXT_CRIT_PCT {
        theme::error()
    } else if percent >= CONTEXT_WARN_PCT {
        theme::warning()
    } else {
        theme::success()
    });
    Line::from(vec![
        Span::raw("  "),
        Span::styled("█".repeat(filled), bar_style),
        Span::styled(
            "░".repeat(bar_width.saturating_sub(filled)),
            Style::default().fg(theme::border()),
        ),
        Span::styled(format!("  {percent}%"), bar_style),
    ])
}

fn token_usage_line(tokens: &ContextTokenUsage) -> Line<'static> {
    Line::from(vec![Span::styled(
        format!(
            "  {} / {}",
            format_tokens(tokens.total),
            format_tokens(tokens.budget)
        ),
        Style::default().fg(theme::text()),
    )])
}

fn token_component_lines(tokens: &ContextTokenUsage) -> [Line<'static>; 3] {
    let style = Style::default().fg(theme::subtle());
    [
        Line::from(Span::styled(
            format!(
                "  env  system {} · tools {}{}",
                format_tokens(tokens.system),
                format_tokens(tokens.tools),
                if tokens.tools_over_budget {
                    " · 超预算"
                } else {
                    ""
                }
            ),
            if tokens.tools_over_budget {
                Style::default().fg(theme::warning())
            } else {
                style
            },
        )),
        Line::from(Span::styled(
            format!(
                "       runtime {} · hooks {}",
                format_tokens(tokens.runtime),
                format_tokens(tokens.hooks)
            ),
            style,
        )),
        Line::from(Span::styled(
            format!("  messages {}", format_tokens(tokens.messages)),
            style,
        )),
    ]
}

fn render_footer(f: &mut Frame, rule: Rect, hints_area: Rect, state: &ContextViewState) {
    let start = state.scroll.saturating_add(1).min(state.content_rows);
    let end = state
        .scroll
        .saturating_add(state.viewport_rows)
        .min(state.content_rows);
    let range = format!(" {start}-{end} / {} ", state.content_rows);
    let rule_width = (rule.width as usize)
        .saturating_sub(UnicodeWidthStr::width(range.as_str()))
        .saturating_sub(1);
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(
                format!(" {}", "─".repeat(rule_width)),
                Style::default().fg(theme::inactive()),
            ),
            Span::styled(range, Style::default().fg(theme::subtle())),
        ])),
        rule,
    );
    // 清空确认态替换提示行：警告色明示不可恢复，其余键取消
    if state.confirm_clear {
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::raw(" "),
                Span::styled(
                    "再按 x 确认清空（不可恢复）；按其它键取消",
                    Style::default()
                        .fg(theme::warning())
                        .add_modifier(Modifier::BOLD),
                ),
            ])),
            hints_area,
        );
    } else {
        f.render_widget(Paragraph::new(hints::line(hints::context())), hints_area);
    }
}

fn kind_style(kind: MessageKind) -> Style {
    Style::default().fg(match kind {
        MessageKind::User => theme::success(),
        MessageKind::Assistant => theme::accent(),
        MessageKind::ToolResult => theme::warning(),
        MessageKind::SubAgent => theme::accent(),
        MessageKind::Environment | MessageKind::Hook | MessageKind::Notice => theme::inactive(),
        MessageKind::Compact => theme::warning(),
    })
}

fn compact_label(status: CompactStatus) -> &'static str {
    match status {
        CompactStatus::Idle => "空闲",
        CompactStatus::Running => "后台摘要生成中",
        CompactStatus::Pending => "摘要等待应用",
    }
}

fn compact_style(status: CompactStatus) -> Style {
    Style::default().fg(match status {
        CompactStatus::Idle => theme::success(),
        CompactStatus::Running => theme::accent(),
        CompactStatus::Pending => theme::warning(),
    })
}

fn distribution(values: &[(MessageKind, usize)], width: usize) -> String {
    let joined = values
        .iter()
        .map(|(kind, count)| format!("{kind} {count}"))
        .collect::<Vec<_>>()
        .join(" · ");
    text::truncate_width(&joined, width)
}

fn custom_sender_distribution(snapshot: &ContextSnapshot, width: usize) -> String {
    let joined = snapshot
        .stats
        .message_by_sender
        .iter()
        .filter(|(sender, _)| !is_default_sender(sender))
        .map(|(sender, count)| format!("{sender} {count}"))
        .collect::<Vec<_>>()
        .join(" · ");
    text::truncate_width(&joined, width)
}

fn is_default_sender(sender: &str) -> bool {
    matches!(
        sender,
        "user" | "assistant" | "tool" | "environment" | "hook" | "system"
    )
}

fn mini_bar(count: usize, max: usize, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let filled = (count.saturating_mul(width) / max.max(1)).min(width);
    format!("{}{}", "▰".repeat(filled), "▱".repeat(width - filled))
}

fn format_timestamp(unix_ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(unix_ms)
        .map(|time| time.with_timezone(&Local).format("%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "--".into())
}

fn format_tokens(tokens: u32) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}m", tokens as f64 / 1_000_000.0)
    } else if tokens >= 10_000 {
        format!("{:.0}k", tokens as f64 / 1_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{content_summary, format_tokens};
    use crate::app::App;
    use crate::test_support::test_app;
    use wem_primitives::{ContentBlock, MessageSender};
    use wem_protocol::wire::agent::context::{
        CompactStatus, ContextEntry, ContextEntryStats, ContextRuntime, ContextSnapshot,
        ContextTokenUsage, ContextToolDefinition, ContextToolSet,
    };
    use wem_protocol::wire::agent::message::{Message, MessageKind};

    #[test]
    fn combines_content_blocks_for_the_list_preview() {
        let message = Message::assistant_blocks(
            MessageSender::agent("sub-1"),
            vec![
                ContentBlock::Text {
                    text: "  先读取\n配置文件 ".into(),
                },
                ContentBlock::ToolUse {
                    id: "call-1".into(),
                    name: "read_file".into(),
                    input: serde_json::json!({"path": "wem.json"}),
                },
            ],
        );
        assert_eq!(
            content_summary(&message, 200, &HashMap::new()),
            "read_file  {\"path\":\"wem.json\"}  │  先读取 配置文件"
        );
    }

    #[test]
    fn tool_previews_include_arguments_and_result_body() {
        let call = Message::assistant_blocks(
            MessageSender::new(MessageSender::ASSISTANT),
            vec![ContentBlock::ToolUse {
                id: "call-1".into(),
                name: "read_file".into(),
                input: serde_json::json!({"path": "main.ts"}),
            }],
        );
        let result = Message::tool_result("call-1", "文件第一行\n文件第二行", false);
        let names = HashMap::from([("call-1".to_string(), "read_file".to_string())]);

        assert_eq!(
            content_summary(&call, 200, &names),
            "read_file  {\"path\":\"main.ts\"}"
        );
        assert_eq!(
            content_summary(&result, 200, &names),
            "read_file · 文件第一行 文件第二行"
        );
    }

    #[test]
    fn formats_token_counts_for_the_summary() {
        assert_eq!(format_tokens(999), "999");
        assert_eq!(format_tokens(1_500), "1.5k");
        assert_eq!(format_tokens(42_000), "42k");
        assert_eq!(format_tokens(2_500_000), "2.5m");
    }

    fn draw_screen(app: &mut App) -> String {
        draw_screen_size(app, 110, 30)
    }

    fn draw_screen_size(app: &mut App, width: u16, height: u16) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| crate::ui::render(frame, app))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .flat_map(|y| (0..buffer.area.width).map(move |x| (x, y)))
            .map(|(x, y)| buffer[(x, y)].symbol())
            .filter(|value| !value.chars().all(char::is_whitespace))
            .collect()
    }

    #[tokio::test]
    async fn page_renders_messages_and_summary() {
        let mut app = test_app().await;
        let user = Message::user("检查上下文").with_created_at_ms(1_700_000_000_000);
        let call = Message::assistant_blocks(
            MessageSender::new(MessageSender::ASSISTANT),
            vec![ContentBlock::ToolUse {
                id: "call-1".into(),
                name: "read_file".into(),
                input: serde_json::json!({"path": "main.ts"}),
            }],
        );
        let result = Message::tool_result("call-1", "工具返回的正文", false);
        let hook = Message::hook("hook note");
        app.context_view.open(ContextSnapshot {
            session_id: "session-1".into(),
            agent_id: "main".into(),
            model: "test".into(),
            entries: vec![
                ContextEntry::System("system prompt".into()),
                ContextEntry::ToolSet(ContextToolSet {
                    generation: 7,
                    deferred_sources: Vec::new(),
                    tools: vec![ContextToolDefinition {
                        name: "read_file".into(),
                        description: "read a file".into(),
                        input_schema: serde_json::json!({"type": "object"}),
                    }],
                }),
                ContextEntry::Runtime(ContextRuntime {
                    initial: true,
                    content: "folder main".into(),
                }),
                ContextEntry::Hook(hook),
                ContextEntry::Message(user),
                ContextEntry::Message(call),
                ContextEntry::Runtime(ContextRuntime {
                    initial: false,
                    content: "folder changed".into(),
                }),
                ContextEntry::Message(result),
            ],
            stats: ContextEntryStats {
                environment_count: 5,
                message_count: 3,
                message_by_kind: vec![
                    (MessageKind::User, 1),
                    (MessageKind::Assistant, 1),
                    (MessageKind::ToolResult, 1),
                ],
                message_by_sender: vec![
                    ("user".into(), 1),
                    ("assistant".into(), 1),
                    ("tool".into(), 1),
                ],
            },
            tokens: ContextTokenUsage {
                system: 1_000,
                tools: 500,
                runtime: 400,
                hooks: 50,
                messages: 10_300,
                total: 12_250,
                budget: 200_000,
                tools_over_budget: false,
            },
            compact: CompactStatus::Idle,
            last_usage: Default::default(),
            recent_usage: Vec::new(),
        });

        let screen = draw_screen(&mut app);

        for expected in [
            "上下文",
            "检查上下文",
            "TOKEN用量",
            "消息类别",
            "12k",
            "main.ts",
            "工具返回的正文",
        ] {
            assert!(
                screen.contains(expected),
                "上下文页面缺少 {expected:?}: {screen}"
            );
        }

        app.context_view
            .set_section(crate::app::ContextSection::Environment);
        let environment = draw_screen(&mut app);
        assert!(
            environment.contains("systemprompt"),
            "Environment 未显示 System"
        );
        assert!(
            environment.contains("read_file"),
            "Environment 未显示工具名"
        );
        assert!(
            environment.contains("readafile"),
            "Environment 未显示工具说明"
        );
        assert!(
            environment.contains("foldermain"),
            "Environment 未显示 Runtime"
        );
        assert!(
            environment.contains("folderchanged"),
            "Environment 未显示 Runtime 更新"
        );
        assert!(environment.contains("hooknote"), "Environment 未显示 Hook");
        let narrow_environment = draw_screen_size(&mut app, 60, 20);
        for expected in ["Environment", "SYSTEM", "read_file"] {
            assert!(
                narrow_environment.contains(expected),
                "60x20 Environment 缺少 {expected:?}: {narrow_environment}"
            );
        }

        app.context_view
            .set_section(crate::app::ContextSection::Messages);
        let messages = draw_screen(&mut app);
        assert!(!messages.contains("hooknote"), "Hook 不应混入 Messages");
        for (width, height) in [(80, 24), (60, 20)] {
            let narrow = draw_screen_size(&mut app, width, height);
            for expected in ["检查上下文", "main.ts", "工具返回的正文"] {
                assert!(
                    narrow.contains(expected),
                    "{width}x{height} 上下文缺少 {expected:?}: {narrow}"
                );
            }
        }
    }
}
