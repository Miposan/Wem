//! PetCat — 终端宠物猫（半方块像素方案）
//!
//! 顶部宠物栏：左侧像素猫 + 气泡，右侧仪表盘。

mod pixel;
mod sprite;
mod state;

use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use crate::cli::app::{App, AppPhase};

pub use state::PetState;

const PET_BAR_HEIGHT: u16 = 7;

pub fn render(f: &mut Frame, area: Rect, app: &App) {
    let mood = app.pet.current_mood(&app.phase);
    let params = sprite::animated_params(mood, app.tick_frame);

    let mut buf = pixel::PixelBuffer::new(sprite::SPRITE_W, sprite::SPRITE_H);
    sprite::draw_cat(&mut buf, &params);
    let cat_lines = pixel::render_pixels(&buf);

    let bubble = app.pet.bubble_text(&app.phase, app.tick_frame);
    let right_lines = build_dashboard(app);

    let mut lines: Vec<Line<'static>> = Vec::new();

    // 6 行猫 + 仪表盘 + 气泡
    for row in 0..6usize {
        let mut spans: Vec<Span<'static>> = Vec::new();

        // 猫像素行
        if row < cat_lines.len() {
            spans.extend(cat_lines[row].spans.iter().cloned());
        } else {
            spans.push(Span::raw(" ".repeat(sprite::SPRITE_W)));
        }

        // 间隙
        spans.push(Span::raw("  "));

        // 气泡（行 0-2）
        match row {
            0 if bubble.is_some() => {
                let t = bubble.as_ref().unwrap();
                spans.push(Span::styled(
                    format!("╭{}╮", "─".repeat(t.len())),
                    Style::default().fg(Color::Cyan),
                ));
            }
            1 if bubble.is_some() => {
                let t = bubble.as_ref().unwrap();
                spans.push(Span::styled("│", Style::default().fg(Color::Cyan)));
                spans.push(Span::styled(t.clone(), Style::default().fg(Color::Cyan)));
                spans.push(Span::styled("│", Style::default().fg(Color::Cyan)));
            }
            2 if bubble.is_some() => {
                let t = bubble.as_ref().unwrap();
                spans.push(Span::styled(
                    format!("╰{}╯", "─".repeat(t.len())),
                    Style::default().fg(Color::Cyan),
                ));
            }
            _ => {}
        }

        // 仪表盘
        if row < right_lines.len() {
            spans.push(Span::raw("  "));
            spans.extend(right_lines[row].iter().cloned());
        }

        lines.push(Line::from(spans));
    }

    // 分隔线
    lines.push(Line::from(Span::styled(
        "─".repeat(area.width as usize),
        Style::default().fg(Color::DarkGray),
    )));

    let bar_area = Rect {
        x: area.x,
        y: area.y,
        width: area.width,
        height: PET_BAR_HEIGHT,
    };
    f.render_widget(Paragraph::new(lines), bar_area);
}

fn build_dashboard(app: &App) -> Vec<Vec<Span<'static>>> {
    let mut rows: Vec<Vec<Span<'static>>> = Vec::new();

    rows.push(vec![
        Span::styled(" model ", Style::default().fg(Color::White).bg(Color::DarkGray)),
        Span::styled(format!(" {} ", app.model), Style::default().fg(Color::Cyan)),
    ]);

    let (phase_text, phase_color) = match &app.phase {
        AppPhase::Idle => ("idle".into(), Color::DarkGray),
        AppPhase::Thinking => {
            let s = crate::cli::app::spinner_char(app.tick_frame);
            (format!("{} thinking", s), Color::Yellow)
        }
        AppPhase::Streaming => {
            let s = crate::cli::app::spinner_char(app.tick_frame);
            (format!("{} responding", s), Color::Green)
        }
        AppPhase::ExecutingTools => {
            let s = crate::cli::app::spinner_char(app.tick_frame);
            (format!("{} tools", s), Color::Cyan)
        }
        AppPhase::WaitingPermission => {
            let s = crate::cli::app::spinner_char(app.tick_frame);
            (format!("{} awaiting", s), Color::Red)
        }
    };
    rows.push(vec![
        Span::styled(" status ", Style::default().fg(Color::White).bg(Color::DarkGray)),
        Span::styled(format!(" {} ", phase_text), Style::default().fg(phase_color)),
    ]);

    if app.total_input_tokens > 0 || app.total_output_tokens > 0 {
        rows.push(vec![
            Span::styled(" tokens ", Style::default().fg(Color::White).bg(Color::DarkGray)),
            Span::styled(
                format!(" {}↓ {}↑ ", app.total_input_tokens, app.total_output_tokens),
                Style::default().fg(Color::DarkGray),
            ),
        ]);
    }

    if app.max_steps > 0 && app.phase != AppPhase::Idle {
        rows.push(vec![
            Span::styled(" step ", Style::default().fg(Color::White).bg(Color::DarkGray)),
            Span::styled(
                format!(" {}/{} ", app.step + 1, app.max_steps),
                Style::default().fg(Color::DarkGray),
            ),
        ]);
    }

    rows
}

pub fn bar_height() -> u16 {
    PET_BAR_HEIGHT
}
