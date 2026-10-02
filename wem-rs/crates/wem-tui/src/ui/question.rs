//! 提问覆盖层 — ask_user 的浮层（居中卡片，逐题选择）
//!
//! 交互：↑↓/jk 移动选项，Enter 确认（中途进下一题、最后一题整批提交），
//! Esc 放弃（按「用户未回答」处理），Ctrl+C 中止本轮。

use ratatui::{
    Frame,
    layout::Rect,
    prelude::Widget,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Padding, Paragraph, Wrap},
};

use super::{text::truncate_width, theme};
use crate::app::App;

/// 提问覆盖层入口（由 screen 在 WaitingQuestion 阶段调用）
pub fn render_question_modal(f: &mut Frame, app: &App, area: Rect) {
    let Some(q) = app.agent.pending_question.as_ref() else { return };
    let Some(question) = q.questions.get(q.current) else { return };

    // 卡片尺寸：60% 宽、最大 80 列；高度随选项数自适应
    let card_w = (area.width as f64 * 0.6).clamp(40.0, 80.0) as u16;
    let card_h = (7u16 + question.options.len() as u16).min(area.height.saturating_sub(4));
    let card_x = area.x + (area.width.saturating_sub(card_w)) / 2;
    let card_y = area.y + (area.height.saturating_sub(card_h)) / 2;
    let card_area = Rect { x: card_x, y: card_y, width: card_w, height: card_h };
    Clear.render(card_area, f.buffer_mut());

    let content_width = card_w.saturating_sub(4) as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();

    // 标题行：header + 进度
    lines.push(Line::from(vec![
        Span::styled(
            format!(" {} ", question.header),
            Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("（第 {}/{} 问）", q.current + 1, q.questions.len()),
            Style::default().fg(theme::subtle()),
        ),
    ]));
    // 问题文字
    lines.push(Line::from(Span::styled(
        format!("  {}", truncate_width(&question.question, content_width.saturating_sub(2))),
        Style::default().fg(theme::text()),
    )));
    lines.push(Line::raw(""));

    // 选项列表（当前光标高亮）
    for (i, opt) in question.options.iter().enumerate() {
        let selected = i == q.cursor;
        let marker = if selected { "▶" } else { " " };
        let style = if selected {
            Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::text())
        };
        let mut spans = vec![Span::styled(
            format!(" {marker} {}. {}", i + 1, opt.label),
            style,
        )];
        if !opt.description.is_empty() {
            spans.push(Span::styled(
                format!("  {}", truncate_width(&opt.description, 40)),
                Style::default().fg(theme::inactive()),
            ));
        }
        lines.push(Line::from(spans));
    }
    lines.push(Line::raw(""));

    // 键位提示
    lines.push(Line::from(vec![
        Span::styled(" [↑↓]", Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD)),
        Span::styled(" 选择  ", Style::default().fg(theme::text())),
        Span::styled("[Enter]", Style::default().fg(theme::success()).add_modifier(Modifier::BOLD)),
        Span::styled(
            if q.current + 1 < q.questions.len() { " 下一问  " } else { " 提交  " },
            Style::default().fg(theme::text()),
        ),
        Span::styled("[Esc]", Style::default().fg(theme::error()).add_modifier(Modifier::BOLD)),
        Span::styled(" 跳过", Style::default().fg(theme::text())),
    ]));

    let title = Line::from(Span::styled(
        " ❓ 提问 ",
        Style::default().fg(theme::warning()).add_modifier(Modifier::BOLD),
    ));
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme::warning()))
        .padding(Padding::uniform(1));
    let para = Paragraph::new(lines).block(block).wrap(Wrap { trim: false });
    f.render_widget(para, card_area);
}
