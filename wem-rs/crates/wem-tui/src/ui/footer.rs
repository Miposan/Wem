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
use crate::app::{App, AppPhase};

/// 渲染 footer（函数式，和 chat/input/pet 一致，无 Widget 中转层）
pub fn render_footer(f: &mut Frame, area: Rect, app: &App) {
    if area.width < 10 || area.height == 0 {
        return;
    }
    let w = area.width as usize;

    // ── 左侧：status + tokens ──
    let mut left: Vec<Span> = Vec::new();

    // status（活跃时显示，idle 显示 ready）
    let (status, status_color) = status_label(app);
    left.push(Span::styled(status, Style::default().fg(status_color)));

    // tokens（累计 > 0 时显示）
    let total = app.env.total_input_tokens + app.env.total_output_tokens;
    if total > 0 {
        left.push(Span::styled("  ", Style::default()));
        left.push(Span::styled(
            format!("{} tok", super::text::fmt_tokens(total)),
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

/// 当前阶段 → status 标签 + 色（footer 左侧第二项）。
/// working 带步数（第 N 轮工具调用，来自 StepProgress 事件）——
/// 走长的多轮任务时能看出进度，不用干等。
fn status_label(app: &App) -> (String, ratatui::style::Color) {
    match app.phase {
        AppPhase::Idle => ("ready".into(), theme::inactive()),
        AppPhase::Thinking => ("thinking".into(), theme::warning()),
        AppPhase::Streaming => ("responding".into(), theme::success()),
        AppPhase::ExecutingTools => {
            let label = if app.chat.step > 0 {
                format!("working {}/{}", app.chat.step, app.chat.max_steps)
            } else {
                "working".into()
            };
            (label, theme::accent())
        }
        AppPhase::WaitingPermission => ("approval".into(), theme::error()),
        AppPhase::WaitingQuestion => ("question".into(), theme::warning()),
        AppPhase::Cancelling => ("cancelling…".into(), theme::warning()),
        AppPhase::Picking => ("picking".into(), theme::inactive()),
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
                push!("⌃R", "历史");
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
            push!("d", "deny always");
        }
        AppPhase::WaitingQuestion => {
            push!("↑↓", "选择");
            push!("⏎", "确认");
            push!("Esc", "跳过");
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
            crate::app::OverlayKind::History => {
                push!("↑↓", "选择");
                push!("⏎", "填入");
                push!("Esc", "关闭");
            }
            crate::app::OverlayKind::Agents => {
                push!("↑↓", "选择");
                push!("⏎", "看过程");
                push!("d", "取消");
                push!("Esc", "关闭");
            }
            crate::app::OverlayKind::AgentDetail => {
                push!("Esc", "返回");
            }
            crate::app::OverlayKind::Rewind => {
                push!("↑↓", "选择");
                push!("⏎", "撤销");
                push!("Esc", "关闭");
            }
            crate::app::OverlayKind::Config => match app.config_form.stage {
                crate::app::config_form::ConfigStage::List => {
                    push!("↑↓", "选择");
                    push!("Enter", "进入");
                    push!("a", "新增");
                    push!("s", "保存");
                }
                crate::app::config_form::ConfigStage::Edit => {
                    push!("↑↓", "字段");
                    push!("Enter", "编辑");
                    push!("r", "拉取");
                    push!("s", "保存");
                    push!("Esc", "返回");
                }
                crate::app::config_form::ConfigStage::PickModel
                | crate::app::config_form::ConfigStage::PickDefault => {
                    push!("↑↓", "选择");
                    push!("Enter", "确定");
                    push!("Esc", "返回");
                }
            },
        },
    }

    hints
}
