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
    let Some(q) = app.agent.pending_question.as_ref() else {
        return;
    };
    let Some(question) = q.questions.get(q.current) else {
        return;
    };

    // 卡片宽度：60%、最大 80 列（高度在内容构建完后按行数定）
    let card_w = (area.width as f64 * 0.6).clamp(40.0, 80.0) as u16;

    let content_width = card_w.saturating_sub(4) as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();

    // 标题行：header + 进度
    lines.push(Line::from(vec![
        Span::styled(
            format!(" {} ", question.header),
            Style::default()
                .fg(theme::accent())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("（第 {}/{} 问）", q.current + 1, q.questions.len()),
            Style::default().fg(theme::subtle()),
        ),
    ]));
    // 问题文字
    lines.push(Line::from(Span::styled(
        format!(
            "  {}",
            truncate_width(&question.question, content_width.saturating_sub(2))
        ),
        Style::default().fg(theme::text()),
    )));
    lines.push(Line::raw(""));

    // 选项列表（当前光标高亮）。选项多时按光标开窗：卡片高度受终端高度
    // 限制，此前光标能一路移到卡外看不见的选项上，回车提交的是屏幕里
    // 没有高亮的那一项
    //   可用选项行 = 卡片上限高 - 边框 2 - 内边距 2 - 固定行 5 - 溢出提示 1
    let max_card_h = area.height.saturating_sub(4);
    let opt_rows = (max_card_h.saturating_sub(10) as usize).max(1);
    let n_opts = question.options.len();
    let start = super::picker::window_start(q.cursor, n_opts, opt_rows);
    let end = (start + opt_rows).min(n_opts);
    for (i, opt) in question.options.iter().enumerate().take(end).skip(start) {
        let selected = i == q.cursor;
        let marker = if selected { "▸" } else { " " };
        let style = if selected {
            Style::default()
                .fg(theme::accent())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::text())
        };
        let mut spans = vec![Span::styled(
            format!(" {marker} {}. {}", i + 1, opt.label),
            style,
        )];
        if !opt.description.is_empty() {
            // 描述预算按卡宽算（固定 40 列在窄卡上会把选项折成两行，
            // 挤掉本已紧凑的卡片高度）
            let used = 6 + unicode_width::UnicodeWidthStr::width(opt.label.as_str());
            let budget = content_width.saturating_sub(used + 2).max(8);
            spans.push(Span::styled(
                format!("  {}", truncate_width(&opt.description, budget)),
                Style::default().fg(theme::inactive()),
            ));
        }
        lines.push(Line::from(spans));
    }
    // 有被窗口挡住的选项：一行说明，别让用户以为就这几项
    if n_opts > opt_rows {
        lines.push(Line::from(Span::styled(
            format!(" … 共 {n_opts} 项，当前第 {} 项", q.cursor + 1),
            Style::default().fg(theme::subtle()),
        )));
    }
    lines.push(Line::raw(""));

    // 键位条目与 footer 同源（hints::QUESTION_*）；卡片给键上语义色
    let (k1, d1) = super::hints::QUESTION_SELECT;
    let (k2, d2) = super::hints::QUESTION_CONFIRM;
    let (k3, d3) = super::hints::QUESTION_SKIP;
    lines.push(Line::from(vec![
        Span::styled(
            format!(" {k1}"),
            Style::default()
                .fg(theme::accent())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" {d1}  "), Style::default().fg(theme::text())),
        Span::styled(
            k2,
            Style::default()
                .fg(theme::success())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" {d2}  "), Style::default().fg(theme::text())),
        Span::styled(
            k3,
            Style::default()
                .fg(theme::error())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" {d3}"), Style::default().fg(theme::text())),
    ]));

    let title = Line::from(Span::styled(
        " 提问 ",
        Style::default()
            .fg(theme::warning())
            .add_modifier(Modifier::BOLD),
    ));
    // 卡片高度按内容行数定（上下边框 2 + 内边距 2；此前写死 7+N 会把
    // 键位提示行裁掉）；上限留 4 行终端余量
    let card_h = (lines.len() as u16 + 4).min(area.height.saturating_sub(4));
    let card_x = area.x + (area.width.saturating_sub(card_w)) / 2;
    let card_y = area.y + (area.height.saturating_sub(card_h)) / 2;
    let card_area = Rect {
        x: card_x,
        y: card_y,
        width: card_w,
        height: card_h,
    };
    Clear.render(card_area, f.buffer_mut());

    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme::warning()))
        .padding(Padding::uniform(1));
    let para = Paragraph::new(lines)
        .block(block)
        .wrap(Wrap { trim: false });
    f.render_widget(para, card_area);
}
