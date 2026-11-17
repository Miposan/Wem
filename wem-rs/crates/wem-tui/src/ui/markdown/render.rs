use ratatui::{
    style::Style,
    text::{Line, Span},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::code::render_code_block;
use super::parse::{MdBlock, ParsedMarkdown};
use super::table::render_table;
use crate::ui::theme;

// ─── Render（宽度感知）──────────────────────────────────────────

pub fn render_parsed(parsed: &ParsedMarkdown, width: u16) -> Vec<Line<'static>> {
    render_parsed_trim(parsed, width, true)
}

/// 同 render_parsed，但可指定是否裁掉末尾空行。流式渲染的**稳定前缀分块**必须
/// 保留末尾空行（trim_trailing=false）：块以空行边界切开，末尾那个空行正是与
/// 下一段的段落间隔；裁掉它，拼接后两段就粘在一起（段落间少一空行）。
pub fn render_parsed_trim(
    parsed: &ParsedMarkdown,
    width: u16,
    trim_trailing: bool,
) -> Vec<Line<'static>> {
    let w = (width.max(1) as usize).max(20);
    let mut lines: Vec<Line<'static>> = Vec::new();

    for block in &parsed.blocks {
        match block {
            MdBlock::Heading { spans } => {
                lines.push(Line::from(spans.clone()));
            }
            MdBlock::HeadingRule => {
                lines.push(Line::from(Span::styled(
                    "─".repeat(w.min(40)),
                    // 内容结构线用 inactive：border(深灰) 在暗底终端上几乎不可见
                    Style::default().fg(theme::inactive()),
                )));
            }
            MdBlock::HardBreak => {
                lines.push(Line::raw(""));
            }
            MdBlock::Paragraph { spans } => {
                lines.extend(wrap_spans(spans, w, "", ""));
            }
            MdBlock::Blank => {
                lines.push(Line::raw(""));
            }
            MdBlock::CodeBlock {
                lang,
                lines: hl_lines,
            } => {
                render_code_block(&mut lines, lang, hl_lines, w);
            }
            MdBlock::Table { aligns, rows } => {
                lines.extend(render_table(rows, aligns, w));
            }
            MdBlock::ListItem { spans } => {
                // spans[0] 是 bullet（含缩进），后续是正文
                // 计算 bullet 宽度用于续行缩进
                let bullet_w = spans.first().map(|s| s.width()).unwrap_or(0);
                let cont_prefix = " ".repeat(bullet_w);
                lines.extend(wrap_spans(spans, w, "", &cont_prefix));
            }
            MdBlock::BlockQuote { spans } => {
                lines.extend(wrap_spans(spans, w, "", "  "));
            }
        }
    }

    // 去掉末尾连续空行
    if trim_trailing {
        while lines
            .last()
            .is_some_and(|l| l.spans.is_empty() || l.spans.iter().all(|s| s.content.is_empty()))
        {
            lines.pop();
        }
    }
    if lines.is_empty() {
        lines.push(Line::raw(""));
    }

    lines
}

// ─── Word-wrap ─────────────────────────────────────────────────

/// Word-wrap 一组 styled spans。cont_prefix 用于续行缩进（列表/引用）。
fn wrap_spans(
    spans: &[Span<'static>],
    max_w: usize,
    _first_prefix: &str,
    cont_prefix: &str,
) -> Vec<Line<'static>> {
    let _ = _first_prefix; // 预留参数，当前未使用
    if spans.is_empty() || max_w == 0 {
        return vec![Line::from("")];
    }

    // 展平为单词（保留空白）
    let words: Vec<(&str, Style)> = spans
        .iter()
        .flat_map(|s| {
            let text: &str = &s.content;
            let st = s.style;
            let mut parts = Vec::new();
            let mut start: Option<usize> = None;
            for (i, ch) in text.char_indices() {
                if ch.is_whitespace() {
                    if let Some(si) = start {
                        parts.push((&text[si..i], st));
                        start = None;
                    }
                    parts.push((&text[i..i + ch.len_utf8()], st));
                } else if start.is_none() {
                    start = Some(i);
                }
            }
            if let Some(si) = start {
                parts.push((&text[si..], st));
            }
            parts
        })
        .collect();

    let cont_w = cont_prefix.width();
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut cur: Vec<Span<'static>> = Vec::new();
    let mut cur_w: usize = 0;
    let mut first_line = true;

    for (word, word_style) in &words {
        let ww = word.width();
        // 超长不可断片段（整段中文、长 URL、长 hash）：按字符硬折。
        // 关键：从**当前行的剩余宽度**继续填，填满才断——此前是先把当前行
        // 整体冲掉再硬折，中文整段无空格几乎必走这条路，结果是「…且 ≤ 」
        // 这种半截行（50 列）被提前折断、右侧大片留白（实拍「莫名其妙换行」）
        if ww > max_w && !word.trim().is_empty() {
            for ch in word.chars() {
                let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
                if cur_w + cw > max_w && !cur.is_empty() {
                    out.push(Line::from(std::mem::take(&mut cur)));
                    first_line = false;
                    cur_w = 0;
                    if !cont_prefix.is_empty() {
                        cur.push(Span::raw(cont_prefix.to_string()));
                        cur_w = cont_w;
                    }
                }
                cur.push(Span::styled(ch.to_string(), *word_style));
                cur_w += cw;
            }
            // 尾段留在当前行，后续单词可继续续接
            continue;
        }
        if cur_w + ww > max_w && !cur.is_empty() && word.trim() != "" {
            out.push(Line::from(std::mem::take(&mut cur)));
            cur_w = 0;
            first_line = false;
        }
        if cur.is_empty() && !first_line && !cont_prefix.is_empty() {
            cur.push(Span::raw(cont_prefix.to_string()));
            cur_w = cont_w;
        }
        cur.push(Span::styled((*word).to_string(), *word_style));
        cur_w += ww;
    }
    if !cur.is_empty() {
        out.push(Line::from(cur));
    }
    if out.is_empty() {
        out.push(Line::from(""));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::markdown::parse;

    /// 端到端宽度不变量：markdown 正文 + 行首 gutter 之后，任何一行的显示宽度
    /// 都不得超过聊天区（实拍「每行结尾多出一截把行挤断」——终端的软换行）
    #[test]
    fn rendered_lines_never_exceed_chat_width() {
        let text = "\
第一段正文，中文混排 about 80 columns wide 的终端下不应该有任何溢出。

| 字段 | 类型 | 说明 |
|------|------|------|
| session_id | String | 会话主键，UUID v7 格式 |
| turn | u32 | 轮次序号 |

```rust
fn main() {
    println!(\"hello, this line is intentionally long to probe the width\");
}
```

- 列表项一：一句话稍微长一点，用来检验列表缩进与折行
- 列表项二：short
";
        // 实际口径：聊天区 80 列 → markdown 渲染宽 = 80 - 2（gutter）
        let chat_width = 80;
        let md_width = (chat_width - 2).max(20) as u16;
        let mut md = render_parsed(&parse(text), md_width);
        crate::ui::streaming::apply_gutter(&mut md, true);
        let w = |line: &Line<'static>| -> usize {
            line.spans
                .iter()
                .map(|s| unicode_width::UnicodeWidthStr::width(s.content.as_ref()))
                .sum()
        };
        for line in &md {
            assert!(
                w(line) <= chat_width,
                "行宽 {} 超过聊天区 {}: {:?}",
                w(line),
                chat_width,
                line
            );
        }
    }

    /// 无空格长文本（整段中文 / 长 URL）按 max_w 硬折：每行不超宽、内容不丢。
    /// 此前整段落进一行，被上层按**整屏宽**兜底折行、续行丢掉正文缩进——
    /// 中文正文最常见的形态正是「一整段没有空格」
    #[test]
    fn wrap_spans_hard_breaks_unbreakable_text() {
        let text = "中文".repeat(30); // 60 个汉字 = 120 显示列
        let spans = vec![Span::styled(text.clone(), Style::default())];
        let lines = wrap_spans(&spans, 20, "", "");
        assert!(
            lines.len() >= 6,
            "120 列按 20 折至少 6 行，实际 {}",
            lines.len()
        );
        for (i, l) in lines.iter().enumerate() {
            assert!(l.width() <= 20, "第 {i} 行超宽: {} 列", l.width());
        }
        let joined: String = lines.iter().map(|l| l.to_string()).collect();
        assert_eq!(joined, text, "内容一字不丢");
    }

    /// 短前缀 + 超长中文段：超长段要**续满当前行**再硬折，不能把半截行
    /// 提前冲掉（实拍：行尾「…且 ≤ 」只有 50 列就换行，右侧大片留白）
    #[test]
    fn hard_break_continues_the_current_line() {
        let spans = vec![Span::styled(
            "表格的宽度账我核过了：数据行与表头重线严格等宽且 ≤ 可用宽，边界退让链也闭合——不是表格的问题。\
             折行函数本身也没有「满宽误折」。要精确定位「莫名其妙的换行」，需要你指一下位置："
                .to_string(),
            Style::default(),
        )];
        let max_w = 78;
        let lines = wrap_spans(&spans, max_w, "", "");
        for (i, l) in lines.iter().enumerate() {
            assert!(l.width() <= max_w, "第 {i} 行超宽: {} 列", l.width());
        }
        // 除末行外，每行都应接近满宽（短前缀不该导致提前折断）
        for (i, l) in lines.iter().enumerate().take(lines.len() - 1) {
            assert!(
                l.width() + 2 >= max_w,
                "第 {i} 行只有 {} 列，明显提前折断: {l:?}",
                l.width()
            );
        }
    }
}
