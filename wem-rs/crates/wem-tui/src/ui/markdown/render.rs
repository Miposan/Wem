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

pub fn render_parsed(parsed: &ParsedMarkdown, width: usize) -> Vec<Line<'static>> {
    render_parsed_trim(parsed, width, true)
}

/// 同 render_parsed，但可指定是否裁掉末尾空行。流式渲染的**稳定前缀分块**必须
/// 保留末尾空行（trim_trailing=false）：块以空行边界切开，末尾那个空行正是与
/// 下一段的段落间隔；裁掉它，拼接后两段就粘在一起（段落间少一空行）。
pub fn render_parsed_trim(
    parsed: &ParsedMarkdown,
    width: usize,
    trim_trailing: bool,
) -> Vec<Line<'static>> {
    // 排版宽 = 聊天区宽 - 行首 gutter（口径唯一定义在 streaming::body_width）。
    // 这里不留任何地板：留一格地板就会排出一行比聊天区还宽的内容，那行随后
    // 被兜底折行从中间劈开——实拍「正文莫名折断 / 右边界被顶出去」
    let w = width.max(1);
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
                lines.extend(wrap_spans(spans, w, ""));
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
                lines.extend(wrap_spans(spans, w, &cont_prefix));
            }
            MdBlock::BlockQuote { spans } => {
                lines.extend(wrap_spans(spans, w, "  "));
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

/// Word-wrap 一组 styled spans。cont_prefix 用于续行缩进（列表 / 引用）。
///
/// 三条不变量——终端上那些「莫名其妙的换行」都源于它们被破坏：
/// 1. 每行显示宽 ≤ max_w。多出一格，终端就把整行软换成两行，视觉上是正文在
///    内容中间被折断，右边界还被顶出去一格。
/// 2. 行首不留空格。空白是断行点，不是内容。
/// 3. 超长不可断片段（整段中文、长 URL、长 hash）按字符硬折，内容一字不丢。
fn wrap_spans(spans: &[Span<'static>], max_w: usize, cont_prefix: &str) -> Vec<Line<'static>> {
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
        // 空白单独处理：行首不补空格，行宽放不下就直接丢。此前空白不参与
        // 断行判断，行尾那个空格会把整行顶到 max_w+1，终端随后软换行——
        // 屏幕上就是「内容中间莫名其妙换行」，右边界还被顶出去一格
        if word.trim().is_empty() {
            if cur.is_empty() || cur_w + ww > max_w {
                continue;
            }
            cur.push(Span::styled((*word).to_string(), *word_style));
            cur_w += ww;
            continue;
        }
        // 超长不可断片段（整段中文、长 URL、长 hash）：按字符硬折。
        // 关键：从**当前行的剩余宽度**继续填，填满才断——此前是先把当前行
        // 整体冲掉再硬折，中文整段无空格几乎必走这条路，结果是「…且 ≤ 」
        // 这种半截行（50 列）被提前折断、右侧大片留白（实拍「莫名其妙换行」）
        if ww > max_w {
            for ch in word.chars() {
                let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
                if cur_w + cw > max_w && !cur.is_empty() {
                    flush_line(&mut out, &mut cur);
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
        if cur_w + ww > max_w && !cur.is_empty() {
            flush_line(&mut out, &mut cur);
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
        flush_line(&mut out, &mut cur);
    }
    if out.is_empty() {
        out.push(Line::from(""));
    }
    out
}

/// 收下当前行：行尾空白是断行点，不是内容——留着白占一格，满宽的行还会被
/// 终端软换行成两行（实拍「内容中间莫名换行」正是这个空格顶出来的）
fn flush_line(out: &mut Vec<Line<'static>>, cur: &mut Vec<Span<'static>>) {
    while let Some(last) = cur.last_mut() {
        let keep = last.content.trim_end().len();
        if keep == last.content.len() {
            break;
        }
        if keep == 0 {
            cur.pop();
        } else {
            let tail = last.content[..keep].to_string();
            let style = last.style;
            *last = Span::styled(tail, style);
            break;
        }
    }
    out.push(Line::from(std::mem::take(cur)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::markdown::parse;

    /// 端到端宽度不变量：markdown 正文 + 行首 gutter 之后，任何一行的显示宽度
    /// 都不得超过聊天区（实拍「每行结尾多出一截把行挤断」——终端的软换行）。
    /// 窄终端一起测：排版宽曾经自带 20 列地板，聊天区窄于 22 列时正文比可用宽
    /// 还宽，代码框 / 表格被兜底折行从中间劈成两截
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
        for chat_width in [20usize, 24, 40, 80] {
            // 实际口径：markdown 渲染宽 = 聊天区宽 - gutter（见 streaming::body_width）
            let md_width = crate::ui::streaming::body_width(chat_width);
            let mut md = render_parsed(&parse(text), md_width);
            crate::ui::streaming::apply_gutter(&mut md, true);
            for line in &md {
                assert!(
                    line.width() <= chat_width,
                    "聊天区 {chat_width} 列：行宽 {} 越界: {:?}",
                    line.width(),
                    line.to_string()
                );
            }
        }
    }

    /// 断行点上的空白不进正文：此前空白不参与断行判断，行尾那个空格把整行顶到
    /// max_w + 1，终端随即软换行——屏幕上就是「内容在某些位置被莫名折断」，
    /// 右边界还被顶出去一格。现在行首不补空格、行尾丢弃空格、放不下就丢弃
    #[test]
    fn wrap_spans_leaves_no_boundary_spaces() {
        let spans = vec![Span::raw("aaaaa bb cc")];
        let lines = wrap_spans(&spans, 5, "");
        assert!(lines.len() > 1, "12 列正文放不进 5 列");
        for (i, line) in lines.iter().enumerate() {
            let s = line.to_string();
            assert!(line.width() <= 5, "第 {i} 行超宽: {s:?}");
            assert!(!s.starts_with(' '), "行首不留空格: 第 {i} 行 {s:?}");
            assert!(!s.ends_with(' '), "行尾不留空格: 第 {i} 行 {s:?}");
        }
        let joined: String = lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("");
        // 折成 "aaaaa" + "bb cc"：行内空格是内容，只有断行点上那个消失
        assert_eq!(
            joined, "aaaaabb cc",
            "内容一字不丢（只有断行点上的空格消失）"
        );
    }

    /// 无空格长文本（整段中文 / 长 URL）按 max_w 硬折：每行不超宽、内容不丢。
    /// 此前整段落进一行，被上层按**整屏宽**兜底折行、续行丢掉正文缩进——
    /// 中文正文最常见的形态正是「一整段没有空格」
    #[test]
    fn wrap_spans_hard_breaks_unbreakable_text() {
        let text = "中文".repeat(30); // 60 个汉字 = 120 显示列
        let spans = vec![Span::styled(text.clone(), Style::default())];
        let lines = wrap_spans(&spans, 20, "");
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
        let lines = wrap_spans(&spans, max_w, "");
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
