//! 代码块：**无框线**。用底色（code_bg）铺满整块来分组，不用 ┌─│└ 这类
//! 框线字符——框线一旦随拖选复制出去，粘到编辑器里就是一堆噪声。语言标签
//! 同样会污染复制，一并去掉：语法高亮已经把语言说清楚了。
//!
//! 完成态整块渲染与流式逐行渲染共用同一份形状（同一个 code_content_w），
//! 否则代码块在落定那一刻会「跳」一下。

use ratatui::text::{Line, Span};

use crate::ui::theme;

/// 代码块内容宽度：最宽代码行，钳到可用宽（正文排版宽），下限 4。
/// 这是「代码块能有多宽」的唯一出处——完成态与流式都按它的结果画
pub fn code_content_w(max_w: usize, content_area: usize) -> usize {
    max_w.min(content_area).max(4)
}

/// 一行代码：高亮 spans（截断到 content_w）+ 补白到 content_w，整行铺 code_bg。
/// 截断按 content_w 而不是「可用宽 - 2」：后者宽 2 列，长行会顶出正文排版宽
pub fn code_body_line(hl_spans: &[Span<'static>], content_w: usize) -> Line<'static> {
    let mut line_spans = Vec::new();
    let mut line_w = 0usize;
    for s in hl_spans {
        let cw = s.width();
        if line_w + cw > content_w {
            break;
        }
        line_w += cw;
        line_spans.push(s.clone());
    }
    if line_w < content_w {
        line_spans.push(Span::raw(" ".repeat(content_w - line_w)));
    }
    let mut line = Line::from(line_spans);
    // 底色铺满整行：没有框线之后，分组只靠这一层底
    for span in &mut line.spans {
        span.style = span.style.bg(theme::code_bg());
    }
    line
}

pub(super) fn render_code_block(
    out: &mut Vec<Line<'static>>,
    highlighted: &[Vec<Span<'static>>],
    content_area: usize,
) {
    let max_w = highlighted
        .iter()
        .map(|spans| spans.iter().map(|s| s.width()).sum::<usize>())
        .max()
        .unwrap_or(0);
    let content_w = code_content_w(max_w, content_area);
    for hl_spans in highlighted {
        out.push(code_body_line(hl_spans, content_w));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn width_of(line: &Line<'static>) -> usize {
        line.spans.iter().map(Span::width).sum()
    }

    /// 无框线：块里不应出现 ┌ ─ │ └ 这些字符——它们会被拖选复制出去
    #[test]
    fn code_lines_have_no_frame_glyphs() {
        let line = code_body_line(&[Span::raw("fn main() {}")], 12);
        let text = line.to_string();
        for glyph in ['┌', '┐', '└', '┘', '─', '│'] {
            assert!(!text.contains(glyph), "不该有框线 {glyph:?}: {text:?}");
        }
    }

    /// 每行宽度都等于 content_w（补白铺满），且整行带代码底色
    #[test]
    fn code_lines_fill_width_with_code_background() {
        for content_w in [4usize, 10, 40] {
            let line = code_body_line(&[Span::raw("x")], content_w);
            assert_eq!(width_of(&line), content_w, "补白到 content_w");
            for span in &line.spans {
                assert_eq!(
                    span.style.bg,
                    Some(theme::code_bg()),
                    "整行（含补白）都要铺代码底色"
                );
            }
        }
    }

    /// 超长代码行只能被截断，不能把块撑宽
    #[test]
    fn overlong_code_line_is_truncated_to_content_width() {
        let line = code_body_line(&[Span::raw("x".repeat(200))], 10);
        assert_eq!(width_of(&line), 10, "{}", line.to_string());
    }
}
