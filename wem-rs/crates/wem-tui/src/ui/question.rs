//! 提问区 — ask_user 的底部面板（逐题选择）
//!
//! 贴在输入框的位置（屏幕底部），**不遮挡上方的对话历史**（对标 Claude
//! Code：提问出现在底部、历史照读，而不是盖住中间的居中弹窗）。面板高度
//! 按内容定、上限约占屏 2/3，宽度铺满，选项多时按光标开窗。
//!
//! 交互：↑↓/jk 移动选项，数字键直选，Enter 确认（中途进下一题、最后一题
//! 整批提交），Esc 放弃（按「用户未回答」处理），Ctrl+C 中止本轮。

use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};

use super::{text::truncate_width, theme};
use crate::app::App;

/// 面板布局：总高度 + 逐条显示的选项数 + 是否需要溢出提示行
struct Panel {
    height: u16,
    shown_opts: usize,
    overflow: bool,
}

/// 底部面板高度（screen 分配这一块；输入框在此期间让位）
pub fn height(app: &App, area_h: u16) -> u16 {
    let n_opts = current_options(app);
    compute_layout(area_h, n_opts).height
}

/// 当前题的选项数（无题 = 0）
fn current_options(app: &App) -> usize {
    app.agent
        .pending_question
        .as_ref()
        .and_then(|q| q.questions.get(q.current))
        .map(|qq| qq.options.len())
        .unwrap_or(0)
}

/// 布局计算：固定行（上下边框 2 + 问题 1 + 提示 1 = 4）+ 选项行（必要时留
/// 1 行溢出提示）。上限 = 屏高 2/3（历史要留得住）
fn compute_layout(area_h: u16, n_opts: usize) -> Panel {
    const FIXED: u16 = 4;
    let max_h = (area_h * 2 / 3).min(area_h);
    let opt_budget = max_h.saturating_sub(FIXED) as usize;
    let (shown_opts, overflow) = if n_opts <= opt_budget {
        (n_opts, false)
    } else {
        // 留 1 行给溢出提示；预算为 0（极小终端）时不强塞选项
        (opt_budget.saturating_sub(1), true)
    };
    let mut height = FIXED + shown_opts as u16;
    if overflow {
        height += 1;
    }
    Panel {
        height: height.min(area_h),
        shown_opts,
        overflow,
    }
}

/// 渲染提问底部面板（由 screen 在 WaitingQuestion 阶段调，区域在底部）。
/// full_h 是**整屏高度**：布局必须与 height() 同源（都按整屏算），否则 render
/// 拿面板自身高度去算，会把选项预算压成 0、只剩问题行（曾因此「看不到选项」）
pub fn render(f: &mut Frame, area: Rect, full_h: u16, app: &App) {
    if area.height == 0 {
        return;
    }
    let Some(q) = app.agent.pending_question.as_ref() else {
        return;
    };
    let Some(question) = q.questions.get(q.current) else {
        return;
    };

    let n_opts = question.options.len();
    let Panel {
        shown_opts,
        overflow,
        ..
    } = compute_layout(full_h, n_opts);
    let content_w = area.width.saturating_sub(4) as usize;

    let mut lines: Vec<Line<'static>> = Vec::new();
    // 问题行：header 徽标 + 问题文字
    lines.push(Line::from(vec![
        Span::styled(
            format!(" {} ", question.header),
            Style::default()
                .fg(theme::on_accent())
                .bg(theme::accent())
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(
            truncate_width(&question.question, content_w.saturating_sub(3)),
            Style::default().fg(theme::text()),
        ),
    ]));

    // 选项列表（按光标开窗）
    let start = super::picker::window_start(q.cursor, n_opts, shown_opts);
    let end = (start + shown_opts).min(n_opts);
    for (i, opt) in question.options.iter().enumerate().take(end).skip(start) {
        let selected = i == q.cursor;
        let marker = if selected { "▸" } else { " " };
        let style = if selected {
            Style::default()
                .fg(theme::accent())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::text())
        };
        let mut spans = vec![Span::styled(
            format!(" {marker} {}. {}", i + 1, opt.label),
            style,
        )];
        if !opt.description.is_empty() {
            let used = 6 + unicode_width::UnicodeWidthStr::width(opt.label.as_str());
            let budget = content_w.saturating_sub(used + 2).max(8);
            spans.push(Span::styled(
                format!("  {}", truncate_width(&opt.description, budget)),
                Style::default().fg(theme::inactive()),
            ));
        }
        lines.push(Line::from(spans));
    }
    // 有被窗口挡住的选项：一行说明，别让用户以为就这几项
    if overflow {
        lines.push(Line::from(Span::styled(
            format!(" … 共 {n_opts} 项，当前第 {} 项", q.cursor + 1),
            Style::default().fg(theme::subtle()),
        )));
    }

    // 键位条目与 footer 同源（hints::QUESTION_*）；面板给键上语义色
    let (k1, d1) = super::hints::QUESTION_SELECT;
    let (k2, d2) = super::hints::QUESTION_CONFIRM;
    let (k3, d3) = super::hints::QUESTION_SKIP;
    lines.push(Line::from(vec![
        Span::styled(
            format!(" {k1}"),
            Style::default()
                .fg(theme::accent())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" {d1}  "), Style::default().fg(theme::text())),
        Span::styled(
            k2,
            Style::default()
                .fg(theme::success())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" {d2}  "), Style::default().fg(theme::text())),
        Span::styled(
            k3,
            Style::default()
                .fg(theme::error())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" {d3}"), Style::default().fg(theme::text())),
    ]));

    // 顶部标题给「问题进度」；上下两条横线（与输入框同款），面板贴着底部
    let title = Line::from(Span::styled(
        format!(" ❓ 提问 · 第 {}/{} 问 ", q.current + 1, q.questions.len()),
        Style::default()
            .fg(theme::warning())
            .add_modifier(Modifier::BOLD),
    ));
    let block = Block::default()
        .title(title)
        .borders(Borders::TOP | Borders::BOTTOM)
        .border_style(Style::default().fg(theme::warning()));
    f.render_widget(Paragraph::new(lines).block(block), area);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 布局：少量选项全展开；多选项开窗 + 溢出提示；高度封顶 2/3 屏
    #[test]
    fn layout_expands_small_and_windows_large() {
        let few = compute_layout(40, 2);
        assert!(!few.overflow);
        assert_eq!(few.shown_opts, 2);
        assert_eq!(few.height, 6, "固定 4 + 2 选项");

        let many = compute_layout(40, 30);
        assert!(many.overflow, "30 项放不下");
        assert!(many.height <= 40 * 2 / 3, "高度封顶 2/3 屏");
        assert!(many.shown_opts >= 1);
    }

    /// 极小终端：高度不超过可用（不越界、不 panic）
    #[test]
    fn layout_never_exceeds_available_height() {
        for h in 1..12u16 {
            let p = compute_layout(h, 6);
            assert!(p.height <= h, "屏高 {h} 时面板高 {} 越界", p.height);
        }
    }
}
