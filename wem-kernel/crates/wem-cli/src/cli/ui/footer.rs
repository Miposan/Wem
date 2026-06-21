//! Footer 状态栏 —— 底部 1 行
//!
//! 职责：**你在干嘛 + 能干嘛**
//! 左侧：mode chip（彩色权限模式）+ status（working/thinking 等动态状态）+ tokens
//! 右侧：key hints（快捷键提示，宽度不足时从右截断）
//!
//! 环境信息（model/context%/git）在 header，不在此重复。

use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use super::theme;
use crate::cli::app::{App, AppPhase, fmt_tokens};

/// 渲染 footer（函数式，和 chat/input/pet 一致，无 Widget 中转层）
pub fn render_footer(f: &mut Frame, area: Rect, app: &App) {
    if area.width < 10 || area.height == 0 {
        return;
    }
    let w = area.width as usize;

    // ── 左侧：mode + status + tokens ──
    let mode_color = theme::mode_color(app.permission_mode);
    let mode_label = theme::mode_label(app.permission_mode);

    let mut left: Vec<Span> = vec![
        // mode chip：彩色背景 + 黑字（最显眼，一眼看出当前权限模式）
        Span::styled(
            format!(" {} ", mode_label),
            Style::default().fg(Color::Black).bg(mode_color).add_modifier(Modifier::BOLD),
        ),
    ];

    // status（活跃时显示，idle 不显示）
    let (status, status_color) = status_label(app);
    if status != "ready" {
        left.push(Span::raw(" "));
        left.push(Span::styled(status, Style::default().fg(status_color)));
    }

    // tokens（累计 > 0 时显示）
    let total = app.total_input_tokens + app.total_output_tokens;
    if total > 0 {
        left.push(Span::styled("  ", Style::default()));
        left.push(Span::styled(
            format!("{} tok", fmt_tokens(total)),
            Style::default().fg(theme::INACTIVE),
        ));
    }

    // ── 右侧：key hints（宽度不足时整体不显示）──
    let hints = key_hints(app);
    let hints_w: usize = hints.iter().map(|s| s.width()).sum();

    let left_w: usize = left.iter().map(|s| s.width()).sum();
    let padding = w.saturating_sub(left_w + hints_w + 2); // 2 = 左右各 1 空格

    let mut all: Vec<Span> = Vec::with_capacity(left.len() + hints.len() + 2);
    all.push(Span::raw(" "));
    all.extend(left);
    if padding > 0 {
        all.push(Span::raw(" ".repeat(padding)));
    }
    // hints 只在宽度够时显示
    if hints_w > 0 && w > left_w + hints_w + 4 {
        all.extend(hints);
    }
    all.push(Span::raw(" "));

    f.render_widget(Paragraph::new(Line::from(all)), area);
}

/// 当前阶段 → status 标签 + 色（footer 左侧第二项）
fn status_label(app: &App) -> (&'static str, ratatui::style::Color) {
    match app.phase {
        AppPhase::Idle => ("ready", theme::INACTIVE),
        AppPhase::Thinking => ("thinking", theme::WARNING),
        AppPhase::Streaming => ("responding", theme::SUCCESS),
        AppPhase::ExecutingTools => ("working", theme::ACCENT),
        AppPhase::WaitingPermission => ("approval", theme::ERROR),
        AppPhase::PickingSession => ("picking", theme::INACTIVE),
    }
}

/// 上下文相关的快捷键提示（footer 右侧）
fn key_hints(app: &App) -> Vec<Span<'static>> {
    let mut hints: Vec<Span<'static>> = Vec::new();
    let key_style = Style::default().fg(theme::SUBTLE).add_modifier(Modifier::BOLD);
    let desc_style = Style::default().fg(theme::SUBTLE);

    macro_rules! push {
        ($key:expr, $desc:expr) => {{
            if !hints.is_empty() {
                hints.push(Span::styled("  ", desc_style));
            }
            hints.push(Span::styled($key, key_style));
            if !$desc.is_empty() {
                hints.push(Span::styled(format!(" {}", $desc), desc_style));
            }
        }};
    }

    match app.phase {
        AppPhase::Idle => {
            if app.input.is_empty() {
                push!("?help", "");
                push!("/cmd", "");
                push!("⇧⇥", "mode");
                push!("⇧↑↓", "scroll");
            }
        }
        AppPhase::Thinking | AppPhase::Streaming | AppPhase::ExecutingTools => {
            push!("⌃C", "cancel");
        }
        AppPhase::WaitingPermission => {
            push!("y", "allow");
            push!("a", "always");
            push!("n", "deny");
        }
        AppPhase::PickingSession => {
            push!("↑↓", "select");
            push!("⏎", "resume");
        }
    }

    hints
}
