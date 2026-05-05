//! PetCat — 终端宠物猫（像素渲染方案）
//!
//! 顶部宠物栏：左侧像素猫 + 气泡，右侧仪表盘。
//! 使用 ratatui-image 自动选择最佳图形协议（Sixel/Kitty/iTerm2/Halfblock）。

pub mod pixel;
pub mod sprite;
mod state;

use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Style},
    text::{Line, Span},
    widgets::Paragraph,
};
use ratatui_image::{Image, Resize};

use crate::cli::app::{App, AppPhase};

pub use state::PetState;

const PET_BAR_HEIGHT: u16 = 7;
const CAT_AREA_W: u16 = 10;
const CAT_AREA_H: u16 = 6;

pub fn render(f: &mut Frame, area: Rect, app: &App) {
    let mood = app.pet.current_mood(&app.phase);
    let params = sprite::animated_params(mood, app.tick_frame);

    let mut buf = pixel::PixelBuffer::new(sprite::SPRITE_W, sprite::SPRITE_H);
    sprite::draw_cat(&mut buf, &params);
    app.pet.color_map().apply(&mut buf);
    let dyn_img = buf.to_dynamic_image();

    let cat_rect = Rect {
        x: area.x,
        y: area.y,
        width: CAT_AREA_W.min(area.width),
        height: CAT_AREA_H.min(area.height),
    };

    if let Ok(protocol) = app.picker.new_protocol(dyn_img, cat_rect, Resize::Fit(None)) {
        f.render_widget(Image::new(&protocol), cat_rect);
    }

    // ── 气泡 + 仪表盘（文本渲染）──
    let bubble = app.pet.bubble_text(&app.phase, app.tick_frame);
    let right_lines = build_dashboard(app);

    let text_x = area.x + CAT_AREA_W + 1;
    let text_w = area.width.saturating_sub(CAT_AREA_W + 1);

    let mut text_lines: Vec<Line<'static>> = Vec::new();

    for row in 0..CAT_AREA_H as usize {
        let mut spans: Vec<Span<'static>> = Vec::new();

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

        if row < right_lines.len() {
            if !spans.is_empty() { spans.push(Span::raw("  ")); }
            spans.extend(right_lines[row].iter().cloned());
        }

        text_lines.push(Line::from(spans));
    }

    let text_area = Rect { x: text_x, y: area.y, width: text_w, height: CAT_AREA_H };
    f.render_widget(Paragraph::new(text_lines), text_area);

    // 分隔线
    let sep = Line::from(Span::styled(
        "─".repeat(area.width as usize),
        Style::default().fg(Color::DarkGray),
    ));
    let sep_area = Rect {
        x: area.x,
        y: area.y + CAT_AREA_H,
        width: area.width,
        height: 1,
    };
    f.render_widget(Paragraph::new(sep), sep_area);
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
