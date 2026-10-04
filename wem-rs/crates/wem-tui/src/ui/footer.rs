//! Footer 状态栏 —— 底部 1 行
//!
//! 职责：你在干嘛 + 能干嘛
//! 左侧：status（working/thinking 等）+ 耗时与中断键 + tokens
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

    // ── 左侧：status + 耗时 + tokens ──
    let mut left: Vec<Span> = Vec::new();

    // status（活跃时显示阶段词 + 步数，空闲显示 idle）
    let (status, status_color) = status_label(app);
    left.push(Span::styled(status, Style::default().fg(status_color)));

    // 耗时与中断键：忙时给「当前动作」的耗时 + 固定位置的中断键——对标 Codex 的
    // 状态行（核心中断入口保持固定视觉位置，不再随右侧 hints 宽度被整条裁掉）；
    // 空闲回落显示「上一轮」耗时。会话级信息放状态区，不进主对话流
    if app.phase.is_busy() {
        if let Some(d) = app.run_started.map(|t| t.elapsed()) {
            left.push(Span::styled(" ", Style::default()));
            left.push(Span::styled(
                format!("({} · ⌃C/Esc 中断)", super::text::fmt_elapsed(d)),
                Style::default().fg(theme::inactive()),
            ));
        }
    } else if let Some(d) = app.last_run_elapsed {
        left.push(Span::styled("  ", Style::default()));
        left.push(Span::styled(
            format!("上轮 {}", super::text::fmt_elapsed(d)),
            Style::default().fg(theme::inactive()),
        ));
    }

    // tokens（累计 > 0 时显示）
    let total = app.env.total_input_tokens + app.env.total_output_tokens;
    if total > 0 {
        left.push(Span::styled("  ", Style::default()));
        left.push(Span::styled(
            format!("{} tok", super::text::fmt_tokens(total)),
            Style::default().fg(theme::inactive()),
        ));
    }

    // ── 右侧：toast 优先（轻反馈短暂顶掉 hints），否则 key hints ──
    let hints = match &app.toast {
        Some((text, _)) => vec![Hint::single(Span::styled(
            format!(" {} ", text),
            Style::default()
                .fg(theme::on_accent())
                .bg(theme::accent())
                .add_modifier(Modifier::BOLD),
        ))],
        None => key_hints(app),
    };
    let left_w: usize = left.iter().map(|s| s.width()).sum();
    let avail = w.saturating_sub(left_w + 3); // 左右各 1 空格 + 中缝
    let mut shown: Vec<Span> = Vec::new();
    let mut used = 0usize;
    for hint in hints {
        // 宽度放不下就整条丢：键与说明是一组，只截到键会留下光杆「⌃R」
        // 这样的键名，用户不知道它干什么
        if used + hint.width > avail {
            break;
        }
        used += hint.width;
        shown.extend(hint.spans);
    }
    let shown_w: usize = shown.iter().map(|s| s.width()).sum();
    let padding = w.saturating_sub(left_w + shown_w + 2); // 2 = 左右各 1 空格

    let mut all: Vec<Span> = Vec::with_capacity(left.len() + shown.len() + 2);
    all.push(Span::raw(" "));
    all.extend(left);
    if padding > 0 {
        all.push(Span::raw(" ".repeat(padding)));
    }
    all.extend(shown);
    all.push(Span::raw(" "));

    f.render_widget(Paragraph::new(Line::from(all)), area);
}

/// 当前阶段 → status 标签 + 色（footer 左侧第二项）。词表单一来源
///（super::units::phase_label）。working 带步数（第 N 轮工具调用，来自
/// StepProgress 事件）——走长的多轮任务时能看出进度，不用干等。
/// max_steps 恒 0（不限步数），故只显示第 N 步
fn status_label(app: &App) -> (String, ratatui::style::Color) {
    let (label, color) = super::units::phase_label(app.phase);
    let label = if app.phase == AppPhase::ExecutingTools
        && app.main.chat.step > 0
        && app.main.chat.max_steps > 0
    {
        format!("{label} {}/{}", app.main.chat.step, app.main.chat.max_steps)
    } else if app.phase == AppPhase::ExecutingTools && app.main.chat.step > 0 {
        format!("{label} {}", app.main.chat.step)
    } else {
        label.to_string()
    };
    (label, color)
}

/// 一条键位提示（键 + 说明 + 前导间隔）：宽度一起算，放不下整条丢
struct Hint {
    spans: Vec<Span<'static>>,
    width: usize,
}

impl Hint {
    fn single(span: Span<'static>) -> Self {
        let width = span.width();
        Self {
            spans: vec![span],
            width,
        }
    }
}

/// 上下文相关的快捷键提示（footer 右侧）
///
/// 提示内容来自 ui::hints（浮层 / 阶段 / 视图各一张表），footer 只负责
/// **按宽度取舍**：键与说明是一组，放不下整条丢
fn key_hints(app: &App) -> Vec<Hint> {
    // 分派与按键路由同源（hints::for_modal 读 App::modal）：审批挂起时给的
    // 就是审批键位，不再借上次浮层的 kind 查错表
    let entries: &[crate::ui::hints::Hint] = crate::ui::hints::for_modal(app);
    let key_style = Style::default()
        .fg(theme::subtle())
        .add_modifier(Modifier::BOLD);
    let desc_style = Style::default().fg(theme::subtle());
    let mut hints: Vec<Hint> = Vec::with_capacity(entries.len());
    for (i, (key, desc)) in entries.iter().enumerate() {
        // 间隔算在后一条上：整条被丢掉时不会留下孤立的空白
        let mut spans: Vec<Span<'static>> = Vec::new();
        let mut width = 0usize;
        if i > 0 {
            spans.push(Span::styled("  ", desc_style));
            width += 2;
        }
        let key = Span::styled(*key, key_style);
        width += key.width();
        spans.push(key);
        if !desc.is_empty() {
            let desc = Span::styled(format!(" {desc}"), desc_style);
            width += desc.width();
            spans.push(desc);
        }
        hints.push(Hint { spans, width });
    }
    hints
}
