use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use unicode_width::UnicodeWidthStr;

use crate::ui::text;
use crate::ui::theme;

// ─── 代码框构件（完成态整块渲染与流式逐行渲染共用同一份形状）──
//
// 三者是「一段代码框」的三个可复用部件：顶框、代码行、底框。完成态
// render_code_block 一次性拼完；流式期围栏逐行追加时逐行调 code_body_line，
// 顶/底框在开合时各出一次。两处共用同一份形状——否则流式与落定后代码框
// 长得不一样（宽度、边框、内衬），代码块在落定那一刻会「跳」一下。

/// 代码框内可画宽度（终端宽 - 2 行首缩进）
pub fn code_inner(width: usize) -> usize {
    width.saturating_sub(2)
}

/// 代码框内容宽度：最宽代码行、钳到可用宽（再留 2 给边框），下限 4
pub fn code_content_w(max_w: usize, width: usize) -> usize {
    max_w.min(code_inner(width).saturating_sub(2)).max(4)
}

/// 顶框：┌─ label ──┐
pub fn code_top_line(lang: &str, content_w: usize) -> Line<'static> {
    let border = Style::default().fg(theme::inactive());
    let label = if lang.is_empty() {
        String::new()
    } else {
        format!(" {} ", lang)
    };
    // 标签超宽时钳到 content_w + 1：不钳的话 label 把顶框撑得比正文/底框宽，
    // 三边对齐的不变量就破了（窄框 + 长语言名是真实组合）
    let label = text::truncate_width(&label, content_w + 1);
    // 顶框总宽要与正文行 / 底框一致（│ + content + │ = content_w + 4）：
    // 2(┌─) + label + bar + 1(┐) = content_w + 4 → bar = content_w + 1 - label。
    // 此前少算一格，┐ 落在 │/┘ 左边一列——三边不齐
    let bar_w = (content_w + 1).saturating_sub(label.width());
    Line::from(vec![
        Span::styled("┌─", border),
        Span::styled(
            label,
            Style::default()
                .fg(theme::subtle())
                .add_modifier(Modifier::ITALIC),
        ),
        Span::styled(format!("{}┐", "─".repeat(bar_w)), border),
    ])
}

/// 一行代码：`│ ` + 高亮 spans（截断到 inner）+ 补白到 content_w + ` │`
pub fn code_body_line(hl_spans: &[Span<'static>], content_w: usize, width: usize) -> Line<'static> {
    let border = Style::default().fg(theme::inactive());
    let inner = code_inner(width);
    let mut line_spans = vec![Span::styled("│ ", border)];
    let mut line_w = 0usize;
    for s in hl_spans {
        let cw = s.width();
        if line_w + cw > inner {
            break;
        }
        line_w += cw;
        line_spans.push(s.clone());
    }
    if line_w < content_w {
        line_spans.push(Span::raw(" ".repeat(content_w - line_w)));
    }
    line_spans.push(Span::styled(" │", border));
    Line::from(line_spans)
}

/// 底框：└────┘
pub fn code_bottom_line(content_w: usize) -> Line<'static> {
    Line::from(Span::styled(
        format!("└{}┘", "─".repeat(content_w + 2)),
        Style::default().fg(theme::inactive()),
    ))
}

pub(super) fn render_code_block(
    out: &mut Vec<Line<'static>>,
    lang: &str,
    highlighted: &[Vec<Span<'static>>],
    width: usize,
) {
    let max_w = highlighted
        .iter()
        .map(|spans| spans.iter().map(|s| s.width()).sum::<usize>())
        .max()
        .unwrap_or(0);
    let content_w = code_content_w(max_w, width);
    out.push(code_top_line(lang, content_w));
    for hl_spans in highlighted {
        out.push(code_body_line(hl_spans, content_w, width));
    }
    out.push(code_bottom_line(content_w));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 代码框三边同宽的不变量：顶框 / 正文行 / 底框显示宽度必须一致，
    /// 否则 ┐ 与 │、┘ 错位（实拍过顶框窄一列）。标签超宽（窄框 + 长语言名）
    /// 也要被钳住，不能让顶框撑破
    #[test]
    fn code_frame_edges_align() {
        let w = |line: &Line<'static>| -> usize {
            line.spans
                .iter()
                .map(|s| unicode_width::UnicodeWidthStr::width(s.content.as_ref()))
                .sum()
        };
        for (lang, content_w) in [("", 8), ("rust", 8), ("rust", 4), ("typescript", 5)] {
            let width = content_w + 4; // 渲染路径的真实入参口径
            let top = code_top_line(lang, content_w);
            let body = code_body_line(&[], content_w, width);
            let bottom = code_bottom_line(content_w);
            assert_eq!(
                w(&top),
                w(&body),
                "顶框与正文行同宽（lang={lang:?} content_w={content_w}）"
            );
            assert_eq!(w(&bottom), w(&body), "底框与正文行同宽");
        }
    }
}
