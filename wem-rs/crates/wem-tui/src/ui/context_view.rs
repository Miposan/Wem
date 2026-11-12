//! ContextWindow 全屏观察页。
//!
//! 左侧按时间顺序展示当前窗口里的 Message，右侧固定展示同一快照的汇总。
//! 页面首次打开时对齐最新消息；滚动后不再自动跟尾。

use chrono::{DateTime, Local, Utc};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};

use wem_protocol::{
    context::{CompactStatus, ContextInspection},
    message::{ContentBlock, Message, MessageKind},
};

use crate::app::ContextViewState;

use super::{hints, text, theme};

pub fn render(f: &mut Frame, state: &mut ContextViewState) {
    let area = f.area();
    f.render_widget(Clear, area);
    let Some(inspection) = state.inspection.take() else {
        return;
    };

    let percent = inspection
        .used_tokens
        .saturating_mul(100)
        .checked_div(inspection.max_tokens)
        .unwrap_or(0);
    let title = Line::from(vec![
        Span::raw(" "),
        Span::styled(
            "ContextWindow",
            Style::default()
                .fg(theme::accent())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(
                "  {} · {}%  ",
                text::truncate_width(&inspection.agent_id, 24),
                percent
            ),
            Style::default().fg(theme::subtle()),
        ),
    ]);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::border()))
        .title(title);
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.width < 20 || inner.height < 3 {
        state.inspection = Some(inspection);
        return;
    }

    let [body, footer] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(inner);
    if inner.width >= 96 {
        let [messages, summary] =
            Layout::horizontal([Constraint::Min(48), Constraint::Length(34)]).areas(body);
        render_messages(f, messages, &inspection, state);
        render_summary(f, summary, &inspection);
    } else if body.height >= 10 {
        let [messages, summary] =
            Layout::vertical([Constraint::Min(5), Constraint::Length(8)]).areas(body);
        render_messages(f, messages, &inspection, state);
        render_compact_summary(f, summary, &inspection);
    } else {
        render_messages(f, body, &inspection, state);
    }
    render_footer(f, footer, state);
    state.inspection = Some(inspection);
}

fn render_messages(
    f: &mut Frame,
    area: Rect,
    inspection: &ContextInspection,
    state: &mut ContextViewState,
) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let width = area.width.saturating_sub(2) as usize;
    let mut lines = Vec::with_capacity(inspection.messages.len().saturating_mul(3));
    for (index, message) in inspection.messages.iter().enumerate() {
        lines.extend(message_lines(index, message, width));
    }
    if lines.is_empty() {
        lines.push(Line::from(Span::styled(
            "  （ContextWindow 为空）",
            Style::default().fg(theme::subtle()),
        )));
    }

    state.sync_viewport(lines.len(), area.height as usize);
    let scroll = state.scroll.min(u16::MAX as usize) as u16;
    f.render_widget(Paragraph::new(lines).scroll((scroll, 0)), area);
}

fn message_lines(index: usize, message: &Message, width: usize) -> [Line<'static>; 3] {
    let time = format_timestamp(message.created_at_ms);
    let sender_width = width.saturating_sub(25).clamp(10, 22);
    let header = Line::from(vec![
        Span::styled(
            format!("  #{:04}  ", index + 1),
            Style::default().fg(theme::subtle()),
        ),
        Span::styled(format!("{time}  "), Style::default().fg(theme::inactive())),
        Span::styled(
            text::truncate_width(message.sender.as_str(), sender_width),
            Style::default().fg(theme::accent()),
        ),
        Span::styled(" · ", Style::default().fg(theme::subtle())),
        Span::styled(message.kind.to_string(), kind_style(message.kind)),
    ]);
    let summary = content_summary(message, width.saturating_sub(8));
    let preview = Line::from(vec![
        Span::raw("        "),
        Span::styled(
            text::truncate_width(&summary, width.saturating_sub(8)),
            Style::default().fg(theme::text()),
        ),
    ]);
    [header, preview, Line::raw("")]
}

fn content_summary(message: &Message, max_width: usize) -> String {
    let mut parts = Vec::new();
    for block in &message.content {
        let part = match block {
            ContentBlock::Text { text: value } => normalize_preview(value, max_width),
            ContentBlock::Thinking { text: value, .. } => {
                format!(
                    "thinking · {}",
                    normalize_preview(value, max_width.saturating_sub(11))
                )
            }
            ContentBlock::ToolUse { name, .. } => format!("tool · {name}"),
            ContentBlock::ToolResult {
                tool_use_id,
                is_error,
                ..
            } => {
                if *is_error {
                    format!("tool error · {tool_use_id}")
                } else {
                    format!("tool result · {tool_use_id}")
                }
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

fn render_summary(f: &mut Frame, area: Rect, inspection: &ContextInspection) {
    if area.width < 12 || area.height < 3 {
        return;
    }
    let block = Block::default()
        .borders(Borders::LEFT)
        .border_style(Style::default().fg(theme::border()))
        .title(Line::from(Span::styled(
            " 概览 ",
            Style::default().fg(theme::subtle()),
        )));
    let inner = block.inner(area);
    f.render_widget(block, area);
    f.render_widget(
        Paragraph::new(summary_lines(area.width.saturating_sub(3), inspection)),
        inner,
    );
}

fn render_compact_summary(f: &mut Frame, area: Rect, inspection: &ContextInspection) {
    if area.width < 12 || area.height < 2 {
        return;
    }
    let block = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(theme::border()));
    let inner = block.inner(area);
    f.render_widget(block, area);
    let width = area.width.saturating_sub(3) as usize;
    let kinds = distribution(&inspection.stats.by_kind, width);
    let senders = sender_distribution(inspection, width);
    let lines = vec![
        compact_line(inspection),
        Line::from(Span::styled(
            text::truncate_width(&format!(" 类别   {kinds}"), width + 3),
            Style::default().fg(theme::subtle()),
        )),
        Line::from(Span::styled(
            text::truncate_width(&format!(" 发送者 {senders}"), width + 3),
            Style::default().fg(theme::subtle()),
        )),
    ];
    f.render_widget(Paragraph::new(lines), inner);
}

fn summary_lines(width: u16, inspection: &ContextInspection) -> Vec<Line<'static>> {
    let width = width as usize;
    let subtle = Style::default().fg(theme::subtle());
    let text_style = Style::default().fg(theme::text());
    let mut lines = vec![
        summary_heading("TOKEN 用量"),
        compact_line(inspection),
        Line::raw(""),
        summary_heading("消息"),
        Line::from(Span::styled(
            format!("  {:>6}", inspection.stats.message_count),
            text_style,
        )),
        Line::raw(""),
        summary_heading("压缩"),
        Line::from(Span::styled(
            format!("  {}", compact_label(inspection.compact)),
            compact_style(inspection.compact),
        )),
        Line::raw(""),
        summary_heading("消息类别"),
    ];
    for (kind, count) in &inspection.stats.by_kind {
        lines.push(Line::from(vec![
            Span::styled(format!("  {:<14}", kind), kind_style(*kind)),
            Span::styled(format!("{count:>4}"), text_style),
        ]));
    }
    lines.push(Line::raw(""));
    lines.push(summary_heading("发送者"));
    for (sender, count) in inspection.stats.by_sender.iter().take(8) {
        let label = text::truncate_width(sender, width.saturating_sub(8));
        lines.push(Line::from(vec![
            Span::styled(
                format!("  {}", text::pad_to_width(&label, width.saturating_sub(8))),
                Style::default().fg(theme::inactive()),
            ),
            Span::styled(format!("{count:>4}"), text_style),
        ]));
    }
    let hidden = inspection.stats.by_sender.len().saturating_sub(8);
    if hidden > 0 {
        lines.push(Line::from(Span::styled(
            format!("  … 另有 {hidden} 个 sender"),
            subtle,
        )));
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

fn compact_line(inspection: &ContextInspection) -> Line<'static> {
    let percent = inspection
        .used_tokens
        .saturating_mul(100)
        .checked_div(inspection.max_tokens)
        .unwrap_or(0);
    Line::from(vec![
        Span::styled(
            format!(
                "  {} / {}",
                format_tokens(inspection.used_tokens),
                format_tokens(inspection.max_tokens)
            ),
            Style::default().fg(theme::text()),
        ),
        Span::styled(
            format!("  {percent}%"),
            Style::default().fg(if percent >= 85 {
                theme::error()
            } else if percent >= 75 {
                theme::warning()
            } else {
                theme::success()
            }),
        ),
    ])
}

fn render_footer(f: &mut Frame, area: Rect, state: &ContextViewState) {
    let start = state.scroll.saturating_add(1).min(state.content_rows);
    let end = state
        .scroll
        .saturating_add(state.viewport_rows)
        .min(state.content_rows);
    let position = format!(" {start}-{end} / {}", state.content_rows);
    let mut line = Line::from(vec![
        Span::styled(position, Style::default().fg(theme::subtle())),
        Span::raw(" "),
    ]);
    line.spans.extend(hints::line(hints::context()).spans);
    f.render_widget(Paragraph::new(line), area);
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

fn sender_distribution(inspection: &ContextInspection, width: usize) -> String {
    let joined = inspection
        .stats
        .by_sender
        .iter()
        .map(|(sender, count)| format!("{sender} {count}"))
        .collect::<Vec<_>>()
        .join(" · ");
    text::truncate_width(&joined, width)
}

fn format_timestamp(unix_ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(unix_ms)
        .map(|time| {
            time.with_timezone(&Local)
                .format("%m-%d %H:%M:%S")
                .to_string()
        })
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
    use super::{content_summary, format_tokens};
    use crate::test_support::test_app;
    use wem_protocol::context::{CompactStatus, ContextInspection, ContextMessageStats};
    use wem_protocol::message::{ContentBlock, Message, MessageKind, MessageSender};

    #[test]
    fn combines_content_blocks_for_the_list_preview() {
        let message = Message::from_parts(
            MessageSender::agent("sub-1"),
            MessageKind::Assistant,
            vec![
                ContentBlock::Text {
                    text: "  先读取\n配置文件 ".into(),
                },
                ContentBlock::ToolUse {
                    id: "call-1".into(),
                    name: "file_read".into(),
                    input: serde_json::json!({"path": "wem.json"}),
                },
            ],
        );
        assert_eq!(
            content_summary(&message, 200),
            "先读取 配置文件  │  tool · file_read"
        );
    }

    #[test]
    fn formats_token_counts_for_the_summary() {
        assert_eq!(format_tokens(999), "999");
        assert_eq!(format_tokens(1_500), "1.5k");
        assert_eq!(format_tokens(42_000), "42k");
        assert_eq!(format_tokens(2_500_000), "2.5m");
    }

    #[tokio::test]
    async fn page_renders_messages_and_summary() {
        let mut app = test_app().await;
        let mut message = Message::user("检查上下文");
        message.created_at_ms = 1_700_000_000_000;
        app.context_view.open(ContextInspection {
            session_id: "session-1".into(),
            agent_id: "main".into(),
            messages: vec![message],
            stats: ContextMessageStats {
                message_count: 1,
                by_kind: vec![(MessageKind::User, 1)],
                by_sender: vec![("user".into(), 1)],
            },
            used_tokens: 12_000,
            max_tokens: 200_000,
            compact: CompactStatus::Idle,
        });

        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(110, 30)).unwrap();
        terminal
            .draw(|frame| crate::ui::render(frame, &mut app))
            .unwrap();
        let buffer = terminal.backend().buffer();
        let screen: String = (0..buffer.area.height)
            .flat_map(|y| (0..buffer.area.width).map(move |x| (x, y)))
            .map(|(x, y)| buffer[(x, y)].symbol())
            .filter(|value| !value.chars().all(char::is_whitespace))
            .collect();

        for expected in [
            "ContextWindow",
            "检查上下文",
            "TOKEN用量",
            "消息类别",
            "12k",
        ] {
            assert!(
                screen.contains(expected),
                "ContextWindow 页面缺少 {expected:?}: {screen}"
            );
        }
    }
}
