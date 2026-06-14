//! 输入区渲染 — 多行输入框 + 光标定位

use super::theme;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};
use unicode_width::UnicodeWidthStr;

use crate::agent::permission::PermissionMode;
use crate::cli::app::{App, AppPhase};

pub fn render(f: &mut Frame, app: &App, area: Rect) {
    // 审批模式：渲染 y/a/n 提示而非输入框
    if app.phase == AppPhase::WaitingPermission {
        render_approval(f, app, area);
        return;
    }

    // 提示符携带权限模式标记（对标 Claude Code shift+tab 模式指示）：
    //   >  绿   default
    //   »auto  黄   accept-edits
    //   »bypass 红   bypass
    let (prompt, prompt_width): (Span, u16) = if app.phase == AppPhase::Idle {
        match app.permission_mode {
            PermissionMode::Default => (
                Span::styled(" > ", Style::default().fg(theme::SUCCESS).add_modifier(Modifier::BOLD)),
                3,
            ),
            PermissionMode::AcceptEdits => (
                Span::styled(" »auto ", Style::default().fg(theme::WARNING).add_modifier(Modifier::BOLD)),
                7,
            ),
            PermissionMode::Bypass => (
                Span::styled(" »bypass ", Style::default().fg(theme::ERROR).add_modifier(Modifier::BOLD)),
                9,
            ),
            PermissionMode::Plan => (
                Span::styled(" »plan ", Style::default().fg(theme::ACCENT).add_modifier(Modifier::BOLD)),
                7,
            ),
        }
    } else {
        (Span::styled(" ... ", Style::default().fg(theme::SUBTLE)), 5)
    };

    // 多行输入：按换行拆分渲染
    let input_lines: Vec<&str> = app.input.split('\n').collect();

    let mut all_lines = Vec::new();
    for (i, line) in input_lines.iter().enumerate() {
        if i == 0 {
            all_lines.push(Line::from(vec![
                prompt.clone(),
                Span::styled(line.to_string(), Style::default().fg(theme::TEXT)),
            ]));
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

    let block = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(theme::SUBTLE));

    let para = Paragraph::new(all_lines).block(block);
    f.render_widget(para, area);

    // 光标位置：按显示宽度定位（中文/emoji 是宽字符，1 char = 2 cells，不能按字符数）。
    // 多行时锚定当前行；行数超出可见区域时 clamp 到末行，避免光标跑出输入区。
    if app.phase == AppPhase::Idle {
        let before: String = app.input.chars().take(app.cursor).collect();
        let row = before.matches('\n').count() as u16;
        let last_line = before.rsplit('\n').next().unwrap_or("");
        let col_in_line = last_line.width() as u16; // 显示宽度（非字符数）
        let col = (if row == 0 { prompt_width + col_in_line } else { 3 + col_in_line })
            .min(area.width.saturating_sub(1));
        let visible_rows = area.height.saturating_sub(1).max(1);
        let display_row = row.min(visible_rows.saturating_sub(1));
        f.set_cursor_position((area.x + col, area.y + 1 + display_row));
    }
}

/// 审批提示渲染 — 显示引擎消息 + y/a/n 快捷键
fn render_approval(f: &mut Frame, app: &App, area: Rect) {
    let (msg, has_always) = match app.pending_permission_ctx.as_ref() {
        Some(ctx) => (ctx.message.as_str(), ctx.allow_rule().is_some()),
        None => ("等待权限请求…", false),
    };

    let max_width = area.width.saturating_sub(4) as usize;
    let truncated = truncate_str(msg, max_width);

    let mut lines = Vec::new();
    lines.push(Line::from(vec![
        Span::styled(" 🔑 ", Style::default().fg(theme::WARNING)),
        Span::styled(truncated, Style::default().fg(theme::WARNING)),
    ]));

    let mut hints: Vec<Span> = vec![
        Span::styled("[y]", Style::default().fg(theme::SUCCESS).add_modifier(Modifier::BOLD)),
        Span::raw(" 允许 "),
    ];
    if has_always {
        hints.push(Span::styled("[a]", Style::default().fg(theme::ACCENT).add_modifier(Modifier::BOLD)));
        hints.push(Span::raw(" 始终允许 "));
    }
    hints.push(Span::styled("[n]", Style::default().fg(theme::ERROR).add_modifier(Modifier::BOLD)));
    hints.push(Span::raw(" 拒绝"));
    lines.push(Line::from(hints));

    let block = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(theme::SUBTLE));
    f.render_widget(Paragraph::new(lines).block(block), area);
}

fn truncate_str(s: &str, max: usize) -> String {
    if max == 0 { return String::new(); }
    if s.chars().count() <= max { return s.to_string(); }
    let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
    t.push('…');
    t
}
