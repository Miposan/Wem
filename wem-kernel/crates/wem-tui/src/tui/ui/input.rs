//! 输入区渲染 — 多行输入框 + 光标定位 + 权限模式提示符
//!
//! 提示符颜色统一走 theme::mode_color（和 footer/header 一致）：
//!   >       default（绿）
//!   »auto   accept-edits（黄）
//!   »bypass bypass（红）
//!   »plan   plan（蓝）
//! 空输入时显示灰色 placeholder（引导用户）。

use super::theme;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};
use unicode_width::UnicodeWidthStr;

use wem_core::agent::permission::PermissionMode;
use crate::tui::app::{App, AppPhase};

pub fn render(f: &mut Frame, app: &App, area: Rect) {
    // 审批阶段：输入区淡色提示（审批由 modal 覆盖层处理）
    if app.phase == AppPhase::WaitingPermission {
        let line = Line::from(vec![
            Span::styled(
                " 🔑 审批中 — 请按 y/a/n 回应上方卡片",
                Style::default().fg(theme::WARNING),
            ),
        ]);
        let block = Block::default()
            .borders(Borders::BOTTOM)
            .border_style(Style::default().fg(theme::SUBTLE));
        f.render_widget(Paragraph::new(line).block(block), area);
        return;
    }

    // 提示符：权限模式 → 符号 + 色（统一来源 theme::mode_color）
    let (prompt, prompt_width): (Span, u16) = if app.phase == AppPhase::Idle {
        let color = theme::mode_color(app.permission_mode);
        let bold = Style::default().fg(color).add_modifier(Modifier::BOLD);
        match app.permission_mode {
            PermissionMode::Default => (Span::styled(" > ", bold), 3),
            PermissionMode::AcceptEdits => (Span::styled(" »auto ", bold), 7),
            PermissionMode::Bypass => (Span::styled(" »bypass ", bold), 9),
            PermissionMode::Plan => (Span::styled(" »plan ", bold), 7),
        }
    } else {
        (Span::styled(" … ", Style::default().fg(theme::SUBTLE)), 3)
    };

    // 空输入时显示灰色 placeholder（引导）
    let is_empty = app.input.is_empty();

    // 多行输入：按换行拆分渲染
    let input_lines: Vec<&str> = app.input.split('\n').collect();
    let mut all_lines = Vec::new();
    for (i, line) in input_lines.iter().enumerate() {
        if i == 0 {
            if is_empty && app.phase == AppPhase::Idle {
                // placeholder：提示符 + 灰色引导文字
                all_lines.push(Line::from(vec![
                    prompt.clone(),
                    Span::styled(
                        "输入消息，Shift+Enter 换行，/ 查看命令",
                        Style::default().fg(theme::SUBTLE),
                    ),
                ]));
            } else {
                all_lines.push(Line::from(vec![
                    prompt.clone(),
                    Span::styled(line.to_string(), Style::default().fg(theme::TEXT)),
                ]));
            }
        } else {
            all_lines.push(Line::from(vec![
                Span::styled("   ", Style::default()),
                Span::styled(line.to_string(), Style::default().fg(theme::TEXT)),
            ]));
        }
    }
    if all_lines.is_empty() {
        all_lines.push(Line::from(prompt));
    }

    // 顶部分隔线颜色随权限模式（视觉强化当前模式）
    let divider_color = if app.phase == AppPhase::Idle {
        theme::mode_color(app.permission_mode)
    } else {
        theme::SUBTLE
    };
    // 只画下边框（Claude Code 风格：输入框下方一条横线，和 footer 分隔）
    let block = Block::default()
        .borders(Borders::BOTTOM)
        .border_style(Style::default().fg(divider_color));

    f.render_widget(Paragraph::new(all_lines).block(block), area);

    // 光标位置：按显示宽度定位（中文/emoji 是宽字符）
    if app.phase == AppPhase::Idle {
        let before: String = app.input.chars().take(app.cursor).collect();
        let row = before.matches('\n').count() as u16;
        let last_line = before.rsplit('\n').next().unwrap_or("");
        let col_in_line = last_line.width() as u16;
        let col = (if row == 0 { prompt_width + col_in_line } else { 3 + col_in_line })
            .min(area.width.saturating_sub(1));
        let visible_rows = area.height.saturating_sub(1).max(1);
        let display_row = row.min(visible_rows.saturating_sub(1));
        // 下边框（Borders::BOTTOM）：顶部无边框，内容从 area.y 开始，光标也从此起
        f.set_cursor_position((area.x + col, area.y + display_row));
    }
}
