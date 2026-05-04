//! 输入区渲染 — 多行输入框 + 光标定位

use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};

use crate::cli::app::{App, AppPhase};

pub fn render(f: &mut Frame, app: &App, area: Rect) {
    let prompt = if app.phase == AppPhase::Idle {
        Span::styled(" > ", Style::default().fg(Color::Green).add_modifier(Modifier::BOLD))
    } else {
        Span::styled(" ... ", Style::default().fg(Color::DarkGray))
    };

    let prompt_width: u16 = if app.phase == AppPhase::Idle { 3 } else { 5 };

    // 多行输入：按换行拆分渲染
    let input_lines: Vec<&str> = app.input.split('\n').collect();

    let mut all_lines = Vec::new();
    for (i, line) in input_lines.iter().enumerate() {
        if i == 0 {
            all_lines.push(Line::from(vec![
                prompt.clone(),
                Span::styled(line.to_string(), Style::default().fg(Color::White)),
            ]));
        } else {
            all_lines.push(Line::from(vec![
                Span::styled("   ", Style::default()),
                Span::styled(line.to_string(), Style::default().fg(Color::White)),
            ]));
        }
    }
    if all_lines.is_empty() {
        all_lines.push(Line::from(prompt));
    }

    let block = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(Color::DarkGray));

    let para = Paragraph::new(all_lines).block(block);
    f.render_widget(para, area);

    // 光标位置：多行下的行列计算
    if app.phase == AppPhase::Idle {
        let chars_before: String = app.input.chars().take(app.cursor).collect();
        let row = chars_before.matches('\n').count() as u16;
        let col_in_line = chars_before.rsplit('\n').next().unwrap_or("").chars().count() as u16;
        let col = if row == 0 { prompt_width + col_in_line } else { 3 + col_in_line };
        f.set_cursor_position((area.x + col, area.y + 1 + row));
    }
}
