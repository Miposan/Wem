//! Footer 状态栏 —— 底部 1 行
//!
//! 职责：你在干嘛 + 能干嘛
//! 左侧：status（working/thinking 等动态状态）+ tokens
//! 右侧：key hints（快捷键提示，宽度不足时从右截断）
//!
//! 环境信息（model/context%/git/权限模式）在 header，不在此重复。

use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use super::theme;
use crate::app::{App, AppPhase, fmt_tokens};

/// 渲染 footer（函数式，和 chat/input/pet 一致，无 Widget 中转层）
pub fn render_footer(f: &mut Frame, area: Rect, app: &App) {
    if area.width < 10 || area.height == 0 {
        return;
    }
    let w = area.width as usize;

    // ── 左侧：status + tokens（mode chip 已移至 header）──
    let mut left: Vec<Span> = Vec::new();

    // status（活跃时显示，idle 显示 ready）
    let (status, status_color) = status_label(app);
    left.push(Span::styled(status, Style::default().fg(status_color)));

    // tokens（累计 > 0 时显示）
    let total = app.env.total_input_tokens + app.env.total_output_tokens;
    if total > 0 {
        left.push(Span::styled("  ", Style::default()));
        left.push(Span::styled(
            format!("{} tok", fmt_tokens(total)),
            Style::default().fg(theme::inactive()),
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
        AppPhase::Idle => ("ready", theme::inactive()),
        AppPhase::Thinking => ("thinking", theme::warning()),
        AppPhase::Streaming => ("responding", theme::success()),
        AppPhase::ExecutingTools => ("working", theme::accent()),
        AppPhase::WaitingPermission => ("approval", theme::error()),
        AppPhase::Cancelling => ("cancelling…", theme::warning()),
        AppPhase::Picking => ("picking", theme::inactive()),
    }
}

/// 上下文相关的快捷键提示（footer 右侧）
fn key_hints(app: &App) -> Vec<Span<'static>> {
    let mut hints: Vec<Span<'static>> = Vec::new();
    let key_style = Style::default().fg(theme::subtle()).add_modifier(Modifier::BOLD);
    let desc_style = Style::default().fg(theme::subtle());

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
            if app.input.text.is_empty() {
                push!("?", "help");
                push!("/cmd", "命令");
                push!("⇥", "docs");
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
        AppPhase::Cancelling => {
            push!("⌃C", "force idle");
        }
        AppPhase::Picking => match app.picker.kind {
            crate::app::OverlayKind::Session => {
                push!("↑↓", "选择");
                push!("⏎", "恢复");
                push!("d", "删除");
                push!("字符", "过滤");
                push!("Tab", "切范围");
            }
            crate::app::OverlayKind::Model => {
                push!("↑↓", "选择");
                push!("⏎", "切换");
            }
            crate::app::OverlayKind::Help => {
                push!("Esc", "关闭");
            }
            crate::app::OverlayKind::Project => {
                push!("↑↓", "选择");
                push!("⏎", "切换项目");
            }
        },
    }

    hints
}
