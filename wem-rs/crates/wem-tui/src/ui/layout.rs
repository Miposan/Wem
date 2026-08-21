//! 聊天区视觉行测量 —— 按终端宽度把逻辑行 wrap 成视觉行。
//!
//! 为什么自建而不依赖 ratatui Paragraph::wrap：后者内部折叠超长行，
//! 但调用方拿不到折叠后的真实行数，导致 auto_scroll 到底不准、
//! 滚动指示无法判断真实溢出。这里显式测量，让虚拟滚动与滚动指示共用同一份精确数据。

use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

/// 把单个逻辑 Line 按显示宽度 width wrap 成若干视觉行。
///
/// 逐字符按 unicode 显示宽度累加，超出宽度即断行；保留各 Span 样式。
/// 字符级断行（中文无词边界，词级 wrap 不通用），对标终端通用换行行为。
pub fn wrap_line(line: &Line<'static>, width: usize) -> Vec<Line<'static>> {
    if width == 0 {
        return vec![line.clone()];
    }
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut cur: Vec<Span<'static>> = Vec::new(); // 当前行已落定的 spans
    let mut cur_w: usize = 0;                     // 当前行已占显示宽度

    for span in &line.spans {
        let style = span.style;
        let mut buf = String::new(); // 当前 span 内尚未落定的片段
        let mut buf_w = 0;

        for ch in span.content.chars() {
            if ch == '\n' {
                // Line 内不应含换行（逻辑行已拆分），保险起见强制断行
                if !buf.is_empty() {
                    cur.push(Span::styled(std::mem::take(&mut buf), style));
                    buf_w = 0;
                }
                out.push(Line::from(std::mem::take(&mut cur)));
                cur_w = 0;
                continue;
            }
            let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
            // 当前行再加该字符即超宽 → 先把当前行落盘（行首单超宽字符除外，避免死循环）
            if cur_w + buf_w + cw > width && !(cur.is_empty() && buf.is_empty()) {
                if !buf.is_empty() {
                    cur.push(Span::styled(std::mem::take(&mut buf), style));
                    buf_w = 0;
                }
                out.push(Line::from(std::mem::take(&mut cur)));
                cur_w = 0;
            }
            buf.push(ch);
            buf_w += cw;
        }
        // span 末尾：把残留 buf 并入当前行（跨 span 累加宽度）
        if !buf.is_empty() {
            cur.push(Span::styled(buf, style));
            cur_w += buf_w;
        }
    }
    out.push(Line::from(cur));
    out
}

/// 同 wrap_lines，但额外返回每个逻辑行在视觉行数组里的起始下标。
/// 供点击映射用：logical_idx → visual_row（再 +scroll = 绝对视觉行）。
pub fn wrap_lines_with_offsets(lines: &[Line<'static>], width: usize) -> (Vec<Line<'static>>, Vec<usize>) {
    let mut out = Vec::new();
    let mut offsets = Vec::with_capacity(lines.len());
    for line in lines {
        offsets.push(out.len());
        out.extend(wrap_line(line, width));
    }
    (out, offsets)
}

/// 居中弹窗区域（标准 ratatui 配方；config_form / picker 共用）
pub(crate) fn centered_rect(percent_x: u16, percent_y: u16, area: ratatui::layout::Rect) -> ratatui::layout::Rect {
    use ratatui::layout::{Constraint, Layout};
    let v = Layout::vertical([
        Constraint::Percentage((100 - percent_y) / 2),
        Constraint::Percentage(percent_y),
        Constraint::Percentage((100 - percent_y) / 2),
    ])
    .split(area);
    Layout::horizontal([
        Constraint::Percentage((100 - percent_x) / 2),
        Constraint::Percentage(percent_x),
        Constraint::Percentage((100 - percent_x) / 2),
    ])
    .split(v[1])[1]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::theme;
    use ratatui::style::Style;
    use ratatui::text::Span;

    fn raw(s: &str) -> Line<'static> {
        Line::from(Span::raw(s.to_string()))
    }

    #[test]
    fn empty_line_yields_one_visual_line() {
        // 空逻辑行仍占 1 个视觉行（保留消息间空行间距）
        assert_eq!(wrap_line(&raw(""), 10).len(), 1);
    }

    #[test]
    fn short_line_unchanged() {
        let v = wrap_line(&raw("hi"), 10);
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].spans[0].content, "hi");
    }

    #[test]
    fn ascii_wraps_at_width() {
        // width=10：前 10 字符一行，剩余溢出到第二行
        assert_eq!(wrap_line(&raw("abcdefghijklmnop"), 10).len(), 2);
    }

    #[test]
    fn cjk_uses_display_width() {
        // 每个中文显示宽 2；width=4 → 每行容纳 2 字
        let v = wrap_line(&raw("你好世界"), 4);
        assert_eq!(v.len(), 2); // 你好 / 世界
    }

    #[test]
    fn preserves_style_across_wrap() {
        // 单 span 超宽断行，断出的每段都保留原 span 样式
        let line = Line::from(vec![Span::styled(
            "abcdef".to_string(),
            Style::default().fg(theme::error()),
        )]);
        let v = wrap_line(&line, 3);
        assert_eq!(v.len(), 2); // abc / def
        for row in &v {
            assert_eq!(row.spans[0].style.fg, Some(theme::error()));
        }
    }
}

