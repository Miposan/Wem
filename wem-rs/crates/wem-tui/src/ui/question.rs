//! 提问区 — ask_user 的底部面板（逐题选择）
//!
//! 贴在输入框的位置（屏幕底部），**不遮挡上方的对话历史**（对标 Claude
//! Code：提问出现在底部、历史照读）。面板高度按内容定、上限约占屏 2/3，
//! 宽度铺满，选项多时按光标开窗。
//!
//! 对齐成熟 agent 的呈现：每题一个 header 徽标 + 问题 + 可选 detail（辅助
//! 文本）；选项之外**自动追加一个「其它…」项**（自由文本，模型不必写）；
//! 多选时选项带 [x]/[ ] 勾选标记；非阻塞提问显示自动解决倒计时。
//!
//! 交互见 key_handling::handle_question_key。

use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};

use super::text::{fill_bg, truncate_width};
use super::theme;
use crate::app::App;

/// 面板布局：总高度 + 列表（选项 + 「其它」）逐条显示数 + 是否溢出
struct Panel {
    height: u16,
    shown: usize,
    overflow: bool,
}

/// 列表长度 = 选项数 + 1（客户端自动追加的「其它…」项）
fn list_len(question: &wem_protocol::event::UserQuestion) -> usize {
    question.options.len() + 1
}

/// 选项行主色：选中行用高对比前景（配整行 select_bg 底色），其余用正文色
fn option_style(at_cursor: bool) -> Style {
    if at_cursor {
        Style::default().fg(theme::select_fg()).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme::text())
    }
}

/// 面板布局计算：固定行（上下边框 2 + 问题 1 + 提示 1 + 可选 detail 1）+
/// 逐条展示的列表行（必要时留 1 行溢出提示）。上限 = 屏高 2/3
fn compute_layout(area_h: u16, list_len: usize, has_detail: bool) -> Panel {
    let fixed: u16 = 4 + has_detail as u16;
    let max_h = (area_h * 2 / 3).min(area_h);
    let budget = max_h.saturating_sub(fixed) as usize;
    let (shown, overflow) = if list_len <= budget {
        (list_len, false)
    } else {
        // 留 1 行给溢出提示；预算为 0（极小终端）时不强塞
        (budget.saturating_sub(1), true)
    };
    let mut height = fixed + shown as u16;
    if overflow {
        height += 1;
    }
    Panel {
        height: height.min(area_h),
        shown,
        overflow,
    }
}

/// 当前题的面板尺寸（height 与 render 同源）
fn panel_metrics(app: &App, area_h: u16) -> Option<(Panel, &wem_protocol::event::UserQuestion)> {
    let q = app.agent.pending_question.as_ref()?;
    let question = q.questions.get(q.current)?;
    let p = compute_layout(area_h, list_len(question), question.detail.is_some());
    Some((p, question))
}

/// 底部面板高度（screen 分配这一块；输入框在此期间让位）
pub fn height(app: &App, area_h: u16) -> u16 {
    panel_metrics(app, area_h).map(|(p, _)| p.height).unwrap_or(0)
}

/// 渲染提问底部面板（由 screen 在 WaitingQuestion 阶段调，区域在底部）。
/// full_h 是**整屏高度**：布局必须与 height() 同源（都按整屏算），否则 render
/// 拿面板自身高度去算，会把选项预算压成 0、只剩问题行（曾因此「看不到选项」）
pub fn render(f: &mut Frame, area: Rect, full_h: u16, app: &App) {
    if area.height == 0 {
        return;
    }
    let Some((Panel { shown, overflow, .. }, question)) = panel_metrics(app, full_h) else {
        return;
    };
    let q = app.agent.pending_question.as_ref().expect("panel_metrics 已确认存在");
    let content_w = area.width.saturating_sub(4) as usize;
    let n_opts = question.options.len();
    let list_n = list_len(question);

    let mut lines: Vec<Line<'static>> = Vec::new();
    // 问题行：header 徽标 + 问题文字（多选题后缀「可多选」提示）
    let mut head = vec![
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
    ];
    if question.multi_select {
        head.push(Span::styled(
            "（可多选）",
            Style::default().fg(theme::warning()),
        ));
    }
    lines.push(Line::from(head));

    // 辅助文本（detail）：dim 斜体，缩进在问题下
    if let Some(detail) = question.detail.as_ref().filter(|d| !d.trim().is_empty()) {
        lines.push(Line::from(Span::styled(
            format!("   {}", truncate_width(detail, content_w.saturating_sub(3))),
            Style::default()
                .fg(theme::subtle())
                .add_modifier(Modifier::ITALIC),
        )));
    }

    // 列表（选项 + 「其它…」项，按光标开窗）。选中行整行铺底色（select_bg）——
    // 与浮层列表 / 文档列表同一套视觉，不再只有文字变色
    let selected = q.selected.get(q.current).cloned().unwrap_or_default();
    let custom = q.custom.get(q.current).cloned().flatten().unwrap_or_default();
    let start = super::picker::window_start(q.cursor, list_n, shown);
    let end = (start + shown).min(list_n);
    for i in start..end {
        let at_cursor = i == q.cursor;
        if i < n_opts {
            let opt = &question.options[i];
            // 多选：[x]/[ ] 勾选；单选：光标行用数字号，非光标行留白
            let marker = if question.multi_select {
                if selected.contains(&i) { "[x]" } else { "[ ]" }
            } else if at_cursor {
                "▸"
            } else {
                " "
            };
            let mut spans = vec![Span::styled(
                format!(" {marker} {}. {}", i + 1, opt.label),
                option_style(at_cursor),
            )];
            if !opt.description.is_empty() {
                let used = 9 + unicode_width::UnicodeWidthStr::width(opt.label.as_str());
                let budget = content_w.saturating_sub(used).max(8);
                spans.push(Span::styled(
                    format!("  {}", truncate_width(&opt.description, budget)),
                    Style::default()
                        .fg(if at_cursor { theme::select_fg() } else { theme::inactive() }),
                ));
            }
            let mut line = Line::from(spans);
            if at_cursor {
                fill_bg(&mut line, area.width as usize, theme::select_bg());
            }
            lines.push(line);
        } else {
            // 「其它…」项（自由文本）：光标行整行底色；输入态显示已输入 + 块光标
            let mut spans = vec![Span::styled(
                format!(" {} 其它…", if at_cursor { "✎" } else { " " }),
                option_style(at_cursor),
            )];
            if q.typing {
                spans.push(Span::styled(
                    format!(
                        " {}▍",
                        truncate_width(&custom, content_w.saturating_sub(9))
                    ),
                    Style::default()
                        .fg(theme::select_fg())
                        .add_modifier(Modifier::BOLD),
                ));
            } else if !custom.is_empty() {
                spans.push(Span::styled(
                    format!(" {}", truncate_width(&custom, content_w.saturating_sub(9))),
                    Style::default().fg(theme::inactive()),
                ));
            }
            let mut line = Line::from(spans);
            if at_cursor && !q.typing {
                fill_bg(&mut line, area.width as usize, theme::select_bg());
            }
            lines.push(line);
        }
    }
    if overflow {
        lines.push(Line::from(Span::styled(
            format!(" … 共 {list_n} 项，当前第 {} 项", q.cursor + 1),
            Style::default().fg(theme::subtle()),
        )));
    }

    // 键位行（与 footer 同源）：输入态给「回车提交 / Esc 返回」，选项态给
    // 选择 / 确认 / 跳过（多选补「空格 勾选」）；末尾按需接自动解决倒计时
    let mut hint: Vec<Span> = Vec::new();
    let mut push = |key: &str, desc: &str, color: ratatui::style::Color| {
        if !hint.is_empty() {
            hint.push(Span::styled("  ", Style::default().fg(theme::text())));
        }
        hint.push(Span::styled(
            format!(" {key}"),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ));
        hint.push(Span::styled(
            format!(" {desc}"),
            Style::default().fg(theme::text()),
        ));
    };
    if q.typing {
        let (k, d) = super::hints::QUESTION_SUBMIT;
        push(k, d, theme::success());
        let (k, d) = super::hints::QUESTION_BACK;
        push(k, d, theme::error());
    } else {
        let (k1, d1) = super::hints::QUESTION_SELECT;
        push(k1, d1, theme::accent());
        if question.multi_select {
            let (k, d) = super::hints::QUESTION_TOGGLE;
            push(k, d, theme::accent());
        }
        let (k2, d2) = super::hints::QUESTION_CONFIRM;
        push(k2, d2, theme::success());
        let (k3, d3) = super::hints::QUESTION_SKIP;
        push(k3, d3, theme::error());
    }
    if let Some((_, at)) = q.auto_resolve_at.map(|at| (q.auto_resolution_ms, at))
        && !q.interacted
        && let Some(rem) = at.checked_duration_since(std::time::Instant::now())
    {
        hint.push(Span::styled(
            format!("   ⏳ {} 后按推荐项继续", fmt_countdown(rem)),
            Style::default().fg(theme::warning()),
        ));
    }
    lines.push(Line::from(hint));

    // 顶部标题给「问题进度」；上下两条横线（与输入框同款），面板贴着底部
    let title = Line::from(Span::styled(
        format!(" ❓ 提问 · 第 {}/{} 问 ", q.current + 1, q.questions.len()),
        Style::default().fg(theme::warning()).add_modifier(Modifier::BOLD),
    ));
    let block = Block::default()
        .title(title)
        .borders(Borders::TOP | Borders::BOTTOM)
        .border_style(Style::default().fg(theme::warning()));
    f.render_widget(Paragraph::new(lines).block(block), area);
}

/// 倒计时短格式：35s / 1m05s
fn fmt_countdown(d: std::time::Duration) -> String {
    let s = d.as_secs().saturating_add(u64::from(d.subsec_nanos() > 0));
    if s < 60 {
        format!("{s}s")
    } else {
        format!("{}m{:02}s", s / 60, s % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 布局：少量选项全展开；多选项开窗 + 溢出提示；高度封顶 2/3 屏
    #[test]
    fn layout_expands_small_and_windows_large() {
        let few = compute_layout(40, 3, false); // 2 选项 + 「其它」
        assert!(!few.overflow);
        assert_eq!(few.shown, 3);
        assert_eq!(few.height, 7, "固定 4 + 3 列表项");

        let many = compute_layout(40, 31, false);
        assert!(many.overflow, "31 项放不下");
        assert!(many.height <= 40 * 2 / 3, "高度封顶 2/3 屏");
        assert!(many.shown >= 1);
    }

    /// detail 多占一行；极小终端不越界
    #[test]
    fn layout_accounts_detail_and_fits() {
        let with_detail = compute_layout(40, 3, true);
        assert_eq!(with_detail.height, 8, "固定 5（含 detail）+ 3 列表项");
        for h in 1..12u16 {
            let p = compute_layout(h, 8, true);
            assert!(p.height <= h, "屏高 {h} 时面板高 {} 越界", p.height);
        }
    }
}
