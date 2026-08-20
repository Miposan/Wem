//! 输入区渲染 — 双横线输入框（上线左角带状态标签）+ 光标定位
//!
//! Claude Code 风格：上下两条横线夹住输入内容，上线左角是状态标签
//! （bypass 权限模式常驻；审批时换成审批提示），行内全部留给输入内容。

use super::theme;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};
use unicode_width::UnicodeWidthStr;

use crate::app::{App, AppPhase};

pub fn render(f: &mut Frame, app: &App, area: Rect) {
    // 上线左角的状态标签：权限模式常驻；审批时换成审批提示；
    // 运行中边线淡色（视觉上「锁定」），空闲时 bypass 红色
    let (title, title_style, border_color) = match app.phase {
        AppPhase::WaitingPermission => (
            " 🔑 审批中 — y 允许 / a 始终 / n 拒绝 ",
            Style::default().fg(theme::warning()).add_modifier(Modifier::BOLD),
            theme::warning(),
        ),
        AppPhase::Idle => (
            " ● bypass ",
            Style::default().fg(theme::error()).add_modifier(Modifier::BOLD),
            theme::error(),
        ),
        _ => (
            " ● bypass ",
            Style::default().fg(theme::subtle()),
            theme::subtle(),
        ),
    };
    let block = Block::default()
        .borders(Borders::TOP | Borders::BOTTOM)
        .border_style(Style::default().fg(border_color))
        .title(Line::from(Span::styled(title, title_style)));

    // 内容行（行首 1 空格缩进；空输入显示 placeholder 引导）
    let mut all_lines: Vec<Line> = Vec::new();
    if app.phase == AppPhase::WaitingPermission {
        all_lines.push(Line::from(Span::styled(
            " 等待审批回应…",
            Style::default().fg(theme::subtle()),
        )));
    } else if app.input.text.is_empty() && app.phase == AppPhase::Idle {
        all_lines.push(Line::from(Span::styled(
            " 输入消息，Shift+Enter 换行，/ 查看命令",
            Style::default().fg(theme::subtle()),
        )));
    } else {
        for line in app.input.text.split('\n') {
            all_lines.push(Line::from(vec![
                Span::raw(" "),
                Span::styled(line.to_string(), Style::default().fg(theme::text())),
            ]));
        }
    }
    f.render_widget(Paragraph::new(all_lines).block(block), area);

    // 光标定位（仅空闲可编辑；顶部有边框 → 内容从 y+1 起，行首缩进 1 列；
    // 按显示宽度算列——中文/emoji 是宽字符）
    if app.phase == AppPhase::Idle {
        let before: String = app.input.text.chars().take(app.input.cursor).collect();
        let row = before.matches('\n').count() as u16;
        let last_line = before.rsplit('\n').next().unwrap_or("");
        let col = (1 + last_line.width() as u16).min(area.width.saturating_sub(1));
        let visible_rows = area.height.saturating_sub(2).max(1);
        let display_row = row.min(visible_rows.saturating_sub(1));
        f.set_cursor_position((area.x + col, area.y + 1 + display_row));
    }
}
