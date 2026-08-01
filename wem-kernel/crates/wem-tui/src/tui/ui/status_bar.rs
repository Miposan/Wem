//! 状态栏渲染 — 模型名、阶段指示器、spinner

use super::theme;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use crate::tui::app::{App, AppPhase, spinner_char};

pub fn render(f: &mut Frame, area: Rect, app: &App) {
    let phase_style = match &app.phase {
        AppPhase::Idle => Style::default().fg(theme::SUBTLE),
        AppPhase::Thinking => Style::default().fg(theme::WARNING).add_modifier(Modifier::BOLD),
        AppPhase::Streaming => Style::default().fg(theme::SUCCESS),
        AppPhase::ExecutingTools => Style::default().fg(theme::ACCENT),
        AppPhase::WaitingPermission => Style::default().fg(theme::ERROR).add_modifier(Modifier::BOLD),
    };

    let phase_label = if app.phase != AppPhase::Idle {
        let spinner = spinner_char(app.tick_frame);
        format!(" {} {} ", spinner, app.phase.label())
    } else {
        String::new()
    };

    let step_info = if app.max_steps > 0 && app.phase != AppPhase::Idle {
        format!(" {}/{} ", app.step + 1, app.max_steps)
    } else {
        String::new()
    };

    let token_info = if app.total_input_tokens > 0 || app.total_output_tokens > 0 {
        format!(" {}↓ {}↑ ", app.total_input_tokens, app.total_output_tokens)
    } else {
        String::new()
    };

    let line = Line::from(vec![
        Span::styled(" wem ", Style::default().fg(theme::TEXT).bg(theme::SUBTLE)),
        Span::styled(format!(" {} ", app.model), Style::default().fg(theme::ACCENT)),
        Span::styled(phase_label, phase_style),
        Span::styled(step_info, Style::default().fg(theme::SUBTLE)),
        Span::styled(token_info, Style::default().fg(theme::SUBTLE)),
        Span::styled(" Shift↑↓ scroll  Ctrl+C cancel ", Style::default().fg(theme::SUBTLE)),
    ]);

    f.render_widget(Paragraph::new(line), area);
}
