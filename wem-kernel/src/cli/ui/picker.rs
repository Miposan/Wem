//! Session 选择浮层 — /resume 时渲染历史会话列表（居中弹窗）。
//!
//! 设计对标 Claude Code 的 /resume：标题（首条用户消息）+ 消息数 + 时间，
//! ↑↓/jk 导航，Enter 恢复，Esc 取消。覆盖在正常布局之上。

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};

use crate::cli::app::App;

/// 渲染 /resume 会话选择浮层（覆盖在正常布局之上）。
pub fn render(f: &mut Frame, app: &App) {
    let area = centered_rect(70, 70, f.area());
    f.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .title(Line::from(vec![
            Span::raw(" "),
            Span::styled("恢复会话", Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)),
            Span::styled("  /resume", Style::default().fg(Color::DarkGray)),
            Span::raw(" "),
        ]));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let mut lines: Vec<Line> = Vec::new();

    if app.resume_items.is_empty() {
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            "  没有历史会话",
            Style::default().fg(Color::DarkGray),
        )));
    } else {
        // 标题列宽 = 浮层内宽 - 尾部统计列（约 34）
        let title_w = (inner.width as usize).saturating_sub(34).max(16);
        for (i, item) in app.resume_items.iter().enumerate() {
            let selected = i == app.resume_selected;
            let marker = if selected { "▶ " } else { "  " };
            let title = truncate_display(&item.title, title_w);
            let count = format!("{}条", item.message_count);
            let time = format_time(&item.updated_at);
            let title_style = if selected {
                Style::default().fg(Color::White).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::Gray)
            };
            lines.push(Line::from(vec![
                Span::styled(marker, Style::default().fg(Color::Cyan)),
                Span::styled(title, title_style),
                Span::raw("  "),
                Span::styled(count, Style::default().fg(Color::DarkGray)),
                Span::raw("  "),
                Span::styled(time, Style::default().fg(Color::DarkGray)),
            ]));
        }
    }

    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled(" ↑↓/jk", Style::default().fg(Color::DarkGray)),
        Span::raw(" 选择 "),
        Span::styled("Enter", Style::default().fg(Color::DarkGray)),
        Span::raw(" 恢复 "),
        Span::styled("Esc", Style::default().fg(Color::DarkGray)),
        Span::raw(" 取消"),
    ]));

    f.render_widget(Paragraph::new(lines), inner);
}

/// ISO 8601（"2026-06-13T12:34:56.789Z"）→ 显示 "06-13 12:34"。
fn format_time(iso: &str) -> String {
    if iso.len() >= 16 {
        // [5..10]="06-13"（月-日），[11..16]="12:34"（时:分）
        format!("{} {}", &iso[5..10], &iso[11..16])
    } else {
        iso.to_string()
    }
}

fn truncate_display(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
    t.push('…');
    t
}

/// 居中弹窗区域（标准 ratatui 配方）
fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let v = Layout::vertical([
        Constraint::Percentage((100 - percent_y) / 2),
        Constraint::Percentage(percent_y),
        Constraint::Percentage((100 - percent_y) / 2),
    ])
    .split(area);
    Layout::horizontal([
        Constraint::Percentage((100 - percent_x) / 2),
        Constraint::Percentage(percent_x),
        Constraint::Percentage((100 - percent_x) / 2),
    ])
    .split(v[1])[1]
}
