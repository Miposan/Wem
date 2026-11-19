//! 代码块：**无框线**。用底色（code_bg）铺满整块来分组，不用 ┌─│└ 这类
//! 框线字符——框线一旦随拖选复制出去，粘到编辑器里就是一堆噪声。语言标签
//! 同样会污染复制，一并去掉：语法高亮已经把语言说清楚了。
//!
//! 完成态整块渲染与流式逐行渲染共用同一份形状（同一个 code_content_w），
//! 否则代码块在落定那一刻会「跳」一下。

use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

use crate::ui::theme;

/// 一行代码按宽度折成若干视觉行，每行补白到 width 并**整行**铺 code_bg。
///
/// 折行而不是截断：终端一窄就把代码切掉，读者会以为那段代码不存在。续行同样
/// 铺底色，块的视觉分组因此不断开；宽度取正文排版宽（不是最长行），否则底色
/// 块右侧缺一角
pub fn code_body_lines(hl_spans: &[Span<'static>], width: usize) -> Vec<Line<'static>> {
    let width = width.max(1);
    let mut rows: Vec<Vec<Span<'static>>> = Vec::new();
    let mut row: Vec<Span<'static>> = Vec::new();
    let mut used = 0usize;

    for span in hl_spans {
        let style = span.style;
        let mut rest: &str = &span.content;
        while !rest.is_empty() {
            let room = width - used;
            let mut taken = 0usize;
            let mut taken_w = 0usize;
            for ch in rest.chars() {
                let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
                if taken_w + cw > room {
                    break;
                }
                taken_w += cw;
                taken += ch.len_utf8();
            }
            if taken == 0 {
                // 本行已满、放不下下一个字符：先换行再重排这一段
                rows.push(std::mem::take(&mut row));
                used = 0;
                continue;
            }
            row.push(Span::styled(rest[..taken].to_string(), style));
            used += taken_w;
            rest = &rest[taken..];
            if used >= width {
                rows.push(std::mem::take(&mut row));
                used = 0;
            }
        }
    }
    if !row.is_empty() || rows.is_empty() {
        rows.push(row);
    }

    rows.into_iter()
        .map(|mut spans| {
            let line_w: usize = spans.iter().map(Span::width).sum();
            if line_w < width {
                spans.push(Span::raw(" ".repeat(width - line_w)));
            }
            let mut line = Line::from(spans);
            // 底色铺满整行：没有框线之后，分组只靠这一层底
            for span in &mut line.spans {
                span.style = span.style.bg(theme::code_bg());
            }
            line
        })
        .collect()
}

pub(super) fn render_code_block(
    out: &mut Vec<Line<'static>>,
    highlighted: &[Vec<Span<'static>>],
    width: usize,
) {
    // 上下各留一行空白：底色块直接贴着正文会显得很挤，与段落间距也不一致
    if out.last().is_none_or(|line| !line.spans.is_empty()) {
        out.push(Line::raw(""));
    }
    for hl_spans in highlighted {
        out.extend(code_body_lines(hl_spans, width));
    }
    out.push(Line::raw(""));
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
        for line in code_body_lines(&[Span::raw("fn main() {}")], 12) {
            let text = line.to_string();
            for glyph in ['┌', '┐', '└', '┘', '─', '│'] {
                assert!(!text.contains(glyph), "不该有框线 {glyph:?}: {text:?}");
            }
        }
    }

    /// 每行宽度都等于 content_w（补白铺满），且整行带代码底色
    #[test]
    fn code_lines_fill_width_with_code_background() {
        for content_w in [4usize, 10, 40] {
            for line in code_body_lines(&[Span::raw("x")], content_w) {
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
    }

    /// 窄终端下折行而不是截断：代码一个字都不能丢（截断会让人以为那段代码不存在）
    #[test]
    fn overlong_code_line_wraps_instead_of_truncating() {
        let source = "x".repeat(200);
        let lines = code_body_lines(&[Span::raw(source.clone())], 10);
        assert_eq!(lines.len(), 20, "200 列内容按 10 列折成 20 行");
        for line in &lines {
            assert_eq!(width_of(line), 10, "{}", line.to_string());
            for span in &line.spans {
                assert_eq!(span.style.bg, Some(theme::code_bg()));
            }
        }
        let joined: String = lines
            .iter()
            .map(|line| line.to_string().trim_end().to_string())
            .collect::<Vec<_>>()
            .join("");
        assert_eq!(joined, source, "折行后拼回来应与原文一致");
    }

    /// 中文按显示宽度折行，不劈开后拼回原样
    #[test]
    fn wide_characters_wrap_on_display_width() {
        let lines = code_body_lines(&[Span::raw("一二三四五")], 4);
        assert_eq!(lines.len(), 3, "五个汉字、每行 4 列 → 2+2+1");
        let joined: String = lines
            .iter()
            .map(|line| line.to_string().trim_end().to_string())
            .collect();
        assert_eq!(joined, "一二三四五");
    }
}
