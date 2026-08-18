//! Session 选择浮层 — /resume 时渲染历史会话列表（居中弹窗）。
//!
//! 设计对标 Claude Code 的 /resume：标题（首条用户消息）+ 消息数 + 时间，
//! ↑↓/jk 导航，Enter 恢复，Esc 取消。覆盖在正常布局之上。

use super::theme;
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};

use crate::app::App;

/// 渲染 /resume 会话选择浮层（覆盖在正常布局之上）。
pub fn render(f: &mut Frame, app: &App) {
    let area = centered_rect(70, 70, f.area());
    f.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::accent()))
        .title(Line::from(vec![
            Span::raw(" "),
            Span::styled("恢复会话", Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD)),
            Span::styled("  /resume", Style::default().fg(theme::subtle())),
            Span::raw(" "),
        ]));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let mut lines: Vec<Line> = Vec::new();

    if app.picker.resume_items.is_empty() {
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            "  没有历史会话",
            Style::default().fg(theme::subtle()),
        )));
    } else {
        // 标题列宽 = 浮层内宽 - 尾部统计列（约 34）
        let title_w = (inner.width as usize).saturating_sub(34).max(16);
        for (i, item) in app.picker.resume_items.iter().enumerate() {
            let selected = i == app.picker.resume_selected;
            let marker = if selected { "▶ " } else { "  " };
            let title = super::text::truncate_display(&item.title, title_w);
            let count = format!("{}条", item.message_count);
            let time = format_time(&item.updated_at);
            let title_style = if selected {
                Style::default().fg(theme::text()).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme::inactive())
            };
            lines.push(Line::from(vec![
                Span::styled(marker, Style::default().fg(theme::accent())),
                Span::styled(title, title_style),
                Span::raw("  "),
                Span::styled(count, Style::default().fg(theme::subtle())),
                Span::raw("  "),
                Span::styled(time, Style::default().fg(theme::subtle())),
            ]));
        }
    }

    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled(" ↑↓/jk", Style::default().fg(theme::subtle())),
        Span::raw(" 选择 "),
        Span::styled("Enter", Style::default().fg(theme::subtle())),
        Span::raw(" 恢复 "),
        Span::styled("Esc", Style::default().fg(theme::subtle())),
        Span::raw(" 取消"),
    ]));

    f.render_widget(Paragraph::new(lines), inner);
}

/// 渲染 / 命令补全浮层（贴在输入框正上方，实时按前缀过滤 COMMANDS）。
/// 选中项整行反色高亮；↑/jk 导航、Tab 补全到选中项、Enter 执行。
pub fn render_commands(f: &mut Frame, app: &App, input_area: Rect) {
    let cands = app.cmd_candidates();
    if cands.is_empty() {
        return;
    }

    let name_w = cands.iter().map(|c| c.name.len()).max().unwrap_or(0);
    // desc 可用宽：浮层不超过输入框宽（长描述截断加省略号，防止浮层撑爆窄终端）
    let avail = (input_area.width as usize).saturating_sub(name_w + 5);
    let desc_w = cands
        .iter()
        .map(|c| c.desc.chars().count().min(avail))
        .max()
        .unwrap_or(0);
    // 浮层内宽 = 前导空格 + 命令名列 + 间距 + 描述列 + 尾留白
    let inner_w = name_w + 2 + desc_w + 2;
    // 全部候选显示，但不超过输入框上方的可用行数（避免浮层溢出顶部）
    let visible = cands.len().min(input_area.y as usize).max(1) as u16;
    let pop = Rect {
        x: input_area.x,
        y: input_area.y.saturating_sub(visible),
        width: (inner_w as u16).min(input_area.width),
        height: visible,
    };
    f.render_widget(Clear, pop);

    let sel = app.input.cmd_selected.min(cands.len() - 1);
    let mut lines: Vec<Line> = Vec::new();
    for (i, c) in cands.iter().enumerate() {
        let selected = i == sel;
        let (name_style, desc_style) = if selected {
            (
                Style::default().fg(theme::select_fg()).bg(theme::accent()).add_modifier(Modifier::BOLD),
                Style::default().fg(theme::select_fg()).bg(theme::accent()),
            )
        } else {
            (
                Style::default().fg(theme::text()),
                Style::default().fg(theme::subtle()),
            )
        };
        // 描述截断到统一列宽（按字符截，加省略号）
        let desc: String = if c.desc.chars().count() > desc_w {
            super::text::truncate_display(c.desc, desc_w)
        } else {
            format!("{:<width$}", c.desc, width = desc_w)
        };
        let mut spans = vec![
            Span::raw(" "),
            Span::styled(format!("{:<width$}", c.name, width = name_w), name_style),
            Span::raw("  "),
            Span::styled(desc, desc_style),
        ];
        // 选中行尾留白也反色，整行铺满高亮（与非选中行的默认背景形成对比）
        if selected {
            spans.push(Span::styled(" ", desc_style));
        }
        lines.push(Line::from(spans));
    }

    f.render_widget(Paragraph::new(lines), pop);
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
