use pulldown_cmark::Alignment;
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use unicode_width::UnicodeWidthStr;

use crate::ui::base::theme;

// ─── 表格渲染 ──────────────────────────────────────────────────

// 形态照抄 codex：没有竖线、没有上下框，列与列之间留 2 空格，只有表头底下
// 一条 ━ 重线把表头与正文分开：
//
//   名称   值    说明
//   ━━━━━  ━━━━  ━━━━━━━━
//   a      1     第一行
//   b      22    第二行
//
// 盒式边框每列要额外吃 5 列宽（竖线 + 格内两侧各 1 空格 + 下一根竖线摊一半），
// 窄终端里列一多总宽就顶出屏幕，右边框直接画到屏幕外——「表格边缘线消失」
// 的根因。去掉竖线后，同样的宽度能摆下更多列。
//
// 宽度安全由 TableLayout 统一负责：列宽从可用宽度推导，总和永不越过 width。

/// 列间空隙（代替竖线）
const TABLE_COLUMN_GAP: usize = 2;
/// 单元格内衬（每格左右各 1 空格，内容不贴着邻列）
const TABLE_CELL_PADDING: usize = 1;
/// 列自然宽下限：内容再短也留 3 格，短列的分隔线段才看得见
const TABLE_MIN_COL_W: usize = 3;
/// 列收缩下限：一个最宽的单字是 2 格（汉字、emoji），再窄 wrap_cell 就折不开
/// 双宽字符（硬折时单个汉字仍占满 2 格），那一行会越过列宽、总宽随之越界
const TABLE_HARD_MIN_COL_W: usize = 2;
/// 表头分隔线字符（重线，与正文里 ─ 的轻线区分）
const TABLE_HEADER_RULE: &str = "━";

/// 一份表格布局：每列内容多宽、格子内衬与列间距。由可用宽度推导一次，数据行
/// 与表头分隔线共用同一份——宽度账只在这里算，别处只管照着画。
struct TableLayout {
    /// 每列内容宽（不含内衬），长度 = 列数
    col_w: Vec<usize>,
    /// 格子内衬：满配 TABLE_CELL_PADDING，极窄终端退让到 0
    pad: usize,
    /// 列间空隙：满配 TABLE_COLUMN_GAP，极窄终端退让到 0
    gap: usize,
}

impl TableLayout {
    /// 骨架宽：内衬 + 列间空隙（不含每列的内容）
    fn chrome(cols: usize, pad: usize, gap: usize) -> usize {
        cols * pad * 2 + cols.saturating_sub(1) * gap
    }

    /// 最小总宽：骨架 + 每列至少 TABLE_HARD_MIN_COL_W 格内容
    fn min_width(cols: usize, pad: usize, gap: usize) -> usize {
        Self::chrome(cols, pad, gap) + cols * TABLE_HARD_MIN_COL_W
    }

    /// 从内容与可用宽度推导布局。先按各列内容最宽给自然宽，再按宽度预算收窄
    /// （水填：只压宽列，短列保持原宽）。骨架放不下时逐级退让——内衬先归零，
    /// 再归零列间空隙。连「每列 2 格」都摊不下就返回 None：这个宽度下表格
    /// 形态没有意义（一列都显示不全），该退回管道文本而不是硬挤或砍列。
    /// 构造上保证任意列数、任意宽度下每行显示宽都不越过 width。
    fn new(rows: &[Vec<String>], cols: usize, width: usize) -> Option<Self> {
        // 各列自然宽 = 该列所有格子里最宽的那个（按显示宽算，汉字占 2 格）
        let mut col_w: Vec<usize> = (0..cols)
            .map(|ci| {
                rows.iter()
                    .filter_map(|row| row.get(ci))
                    .map(|cell| UnicodeWidthStr::width(cell.as_str()))
                    .max()
                    .unwrap_or(0)
                    .max(TABLE_MIN_COL_W)
            })
            .collect();

        // 骨架退让：内衬先让，再让列间空隙（宁可挤，也不越界）
        let mut pad = TABLE_CELL_PADDING;
        while pad > 0 && width < Self::min_width(cols, pad, TABLE_COLUMN_GAP) {
            pad -= 1;
        }
        let gap = if width < Self::min_width(cols, pad, TABLE_COLUMN_GAP) {
            0
        } else {
            TABLE_COLUMN_GAP
        };

        // 骨架归零仍摆不下（终端比「列数 × 2 格」还窄）：交给管道文本兜底
        if width < Self::min_width(cols, pad, gap) {
            return None;
        }

        // 内容预算 = 可用宽 - 骨架（构造上 ≥ 列数 × TABLE_HARD_MIN_COL_W）
        let budget = width - Self::chrome(cols, pad, gap);
        shrink_widths(&mut col_w, budget);
        Some(Self { col_w, pad, gap })
    }
}

/// 把各列宽总和压进预算：从最宽的列开始降水位（水填），宽列让出多余宽度，
/// 短列保持原样——表格里「ID」「数量」这类短列被压窄就认不出了。每列保底
/// TABLE_HARD_MIN_COL_W。
fn shrink_widths(widths: &mut [usize], budget: usize) {
    if widths.is_empty() || widths.iter().sum::<usize>() <= budget {
        return;
    }
    // 二分水位 L：水位下总宽 = Σ min(列宽, L)。预算 ≥ 列数 × 保底宽由
    // TableLayout 保证，所以 L ≥ TABLE_HARD_MIN_COL_W 一定存在
    let mut lo = TABLE_HARD_MIN_COL_W;
    let mut hi = widths.iter().copied().max().unwrap_or(lo).max(lo);
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if widths.iter().map(|w| (*w).min(mid)).sum::<usize>() <= budget {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    for w in widths.iter_mut() {
        *w = (*w).min(lo);
    }
}

/// 表头分隔线：每列画「列宽 + 两侧内衬」个 ━，列间用 gap 个空格断开
fn header_rule(layout: &TableLayout, style: Style) -> Line<'static> {
    let gap = " ".repeat(layout.gap);
    let text = layout
        .col_w
        .iter()
        .map(|w| TABLE_HEADER_RULE.repeat(w + layout.pad * 2))
        .collect::<Vec<_>>()
        .join(&gap);
    Line::from(Span::styled(text, style))
}

/// 摊不下时的退路：把每行拍回管道文本（| a | b | c |）再按宽度折行。这么窄的
/// 地方表格形态没有意义（列都摆不全），但内容一个不丢——砍掉尾部列会丢数据
fn pipe_lines(rows: &[Vec<String>], width: usize, head: Style, cell: Style) -> Vec<Line<'static>> {
    if width < TABLE_HARD_MIN_COL_W {
        return vec![];
    }
    let mut out = Vec::new();
    for (ri, row) in rows.iter().enumerate() {
        let style = if ri == 0 { head } else { cell };
        for seg in wrap_cell(&format!("| {} |", row.join(" | ")), width) {
            out.push(Line::styled(seg, style));
        }
    }
    out
}

pub(super) fn render_table(
    rows: &[Vec<String>],
    aligns: &[Alignment],
    width: usize,
) -> Vec<Line<'static>> {
    if rows.is_empty() {
        return vec![];
    }
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    if cols == 0 {
        return vec![];
    }

    // 表头分隔线是必须看得见的结构线：inactive 中性灰（与代码框边框同色），
    // 不用 border——那档深灰在暗底上等于没画
    let rule_style = Style::default().fg(theme::inactive());
    let cell_style = Style::default().fg(theme::text());
    let head_style = Style::default()
        .fg(theme::accent())
        .add_modifier(Modifier::BOLD);

    let Some(layout) = TableLayout::new(rows, cols, width) else {
        return pipe_lines(rows, width, head_style, cell_style);
    };

    let mut out = Vec::new();
    for (ri, row) in rows.iter().enumerate() {
        let style = if ri == 0 { head_style } else { cell_style };

        // 每格按列宽折行（超长内容折成多行），行高 = 本行折得最多的那格
        let wrapped: Vec<Vec<String>> = (0..cols)
            .map(|ci| {
                wrap_cell(
                    row.get(ci).map(String::as_str).unwrap_or(""),
                    layout.col_w[ci],
                )
            })
            .collect();
        let row_height = wrapped.iter().map(Vec::len).max().unwrap_or(1).max(1);

        for vh in 0..row_height {
            // 本视觉行最后一个有内容的列：它之后的空白不画，行尾不留空格
            let Some(last) = wrapped
                .iter()
                .rposition(|cell| cell.get(vh).is_some_and(|seg| !seg.is_empty()))
            else {
                out.push(Line::default());
                continue;
            };
            let mut spans: Vec<Span<'static>> = Vec::new();
            for (ci, cell) in wrapped.iter().take(last + 1).enumerate() {
                let seg = cell.get(vh).map(String::as_str).unwrap_or("");
                let fill = layout.col_w[ci].saturating_sub(UnicodeWidthStr::width(seg));
                // 对齐只在单元格没折行时生效：折过行的续行各自居中会让文字
                // 左右跳动，读不出这是一格
                let (left, right) = if row_height == 1 {
                    match aligns.get(ci).copied().unwrap_or(Alignment::None) {
                        Alignment::Center => (fill / 2, fill - fill / 2),
                        Alignment::Right => (fill, 0),
                        _ => (0, fill),
                    }
                } else {
                    (0, fill)
                };
                if layout.pad > 0 {
                    spans.push(Span::raw(" ".repeat(layout.pad)));
                }
                if left > 0 {
                    spans.push(Span::raw(" ".repeat(left)));
                }
                spans.push(Span::styled(seg.to_string(), style));
                // 列尾：右补白 + 内衬 + 列间空隙（最后一列到此为止）
                if ci < last {
                    let tail = right + layout.pad + layout.gap;
                    if tail > 0 {
                        spans.push(Span::raw(" ".repeat(tail)));
                    }
                }
            }
            out.push(Line::from(spans));
        }

        // 只分隔表头与正文；正文各行靠列宽和空白分组，满屏横线反而读不出层次
        if ri == 0 && rows.len() > 1 {
            out.push(header_rule(&layout, rule_style));
        }
    }
    out
}

/// 单元格 word-wrap：按显示宽度把文本折成多行（对标 CodeWhale wrap_cell_text）。
/// 单个超长 word 硬折断（不会让任何行超过 max_w）。
fn wrap_cell(text: &str, max_w: usize) -> Vec<String> {
    if text.is_empty() {
        return vec![String::new()];
    }
    if max_w == 0 {
        return vec![text.to_string()];
    }

    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut cur_w = 0usize;

    for word in text.split_whitespace() {
        let ww = unicode_width::UnicodeWidthStr::width(word);
        // 加这个 word 会超宽 → 先收当前行
        if cur_w > 0 && cur_w + 1 + ww > max_w {
            lines.push(std::mem::take(&mut cur));
            cur_w = 0;
        }
        if cur_w > 0 {
            cur.push(' ');
            cur_w += 1;
        }
        if ww > max_w {
            // 单个 word 比列宽还长 → 按字符硬折断
            for ch in word.chars() {
                let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
                if cur_w + cw > max_w && !cur.is_empty() {
                    lines.push(std::mem::take(&mut cur));
                    cur_w = 0;
                }
                cur.push(ch);
                cur_w += cw;
            }
        } else {
            cur.push_str(word);
            cur_w += ww;
        }
    }
    if !cur.is_empty() || lines.is_empty() {
        lines.push(cur);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 表格形态照抄 codex：没有竖线、没有上下框，只有表头底下一整条 ━ 重线。
    /// 盒式边框每列多吃 5 列宽，窄终端里列一多总宽就顶出屏幕
    #[test]
    fn table_is_boxless_with_one_header_rule() {
        let rows = vec![
            vec!["名称".into(), "值".into()],
            vec!["alpha".into(), "1".into()],
            vec!["beta".into(), "22".into()],
        ];
        let lines = render_table(&rows, &[], 80);
        let text = lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        for ch in ['│', '┌', '┐', '└', '┘', '├', '┤', '┬', '┴', '┼'] {
            assert!(!text.contains(ch), "不该再有盒线 {ch:?}：\n{text}");
        }
        let rules = lines
            .iter()
            .filter(|line| line.to_string().contains('━'))
            .count();
        assert_eq!(rules, 1, "只有表头底下一条 ━ 重线：\n{text}");
        assert!(
            lines[1].to_string().starts_with('━'),
            "重线紧跟表头行（正文行之间不画线）：\n{text}"
        );
        // 表头用 head_style：加粗 + 强调色
        let head = lines[0].spans.iter().find(|s| s.content == "名称");
        let head = head.expect("表头文本应是一个独立 span");
        assert!(head.style.add_modifier.contains(Modifier::BOLD), "表头加粗");
        assert_eq!(head.style.fg, Some(theme::accent()));
    }

    /// 任意列数（2 到 6）、任意宽度（20 到 80）、中文混排与超长单元格下，每行
    /// 显示宽都不越过传入的 width。越界会让右侧一列画到屏幕外——旧盒式表格
    /// 在窄终端里正是这样丢掉边缘的
    #[test]
    fn table_never_exceeds_available_width() {
        let samples: Vec<String> = vec![
            String::new(),
            "a".into(),
            "状态".into(),
            "已完成 ok".into(),
            "https://example.com/very/long/path/segment/that/keeps/going".into(),
            "一整段没有空格的中文长文本用来逼硬折行".repeat(3),
            "emoji 🚀 混排".into(),
        ];
        for cols in 2..=6usize {
            let rows: Vec<Vec<String>> = (0..4usize)
                .map(|ri| {
                    (0..cols)
                        .map(|ci| samples[(ri * 3 + ci * 5) % samples.len()].clone())
                        .collect()
                })
                .collect();
            for width in 20..=80usize {
                let lines = render_table(&rows, &[], width);
                for (i, line) in lines.iter().enumerate() {
                    assert!(
                        line.width() <= width,
                        "{cols} 列 / 宽 {width}：第 {i} 行 {} 列越界: {:?}",
                        line.width(),
                        line.to_string()
                    );
                }
            }
        }
    }

    /// 对齐保留：left / center / right 各自补白（最后不补右空白，行尾不留空格）。
    /// 列宽 4 = 内容最宽的 abcd，格子内衬 1 空格
    #[test]
    fn table_keeps_alignment() {
        let rows = vec![vec!["ab".into()], vec!["abcd".into()]];
        let header = |align: Alignment| render_table(&rows, &[align], 40)[0].to_string();
        assert_eq!(header(Alignment::Left), " ab");
        assert_eq!(header(Alignment::Center), "  ab");
        assert_eq!(header(Alignment::Right), "   ab");
        // 满宽的单行格子没有补白，对齐不影响它（[0] 表头、[1] 重线、[2] 正文）
        for align in [Alignment::Left, Alignment::Center, Alignment::Right] {
            assert_eq!(render_table(&rows, &[align], 40)[2].to_string(), " abcd");
        }
    }

    /// 内容超过列宽时折行而不是撑宽：超长单元格把行高撑开，总宽仍守住
    #[test]
    fn table_wraps_overlong_cells_within_width() {
        let long = "一行很长的中文说明文字".repeat(4);
        let rows = vec![vec!["键".into(), "说明".into()], vec![long, "短".into()]];
        let width = 30;
        let lines = render_table(&rows, &[], width);
        for line in &lines {
            assert!(
                line.width() <= width,
                "越界 {} > {width}: {:?}",
                line.width(),
                line.to_string()
            );
        }
        assert!(
            lines.len() > 3,
            "超长内容应折成多行（表头 + 重线 + 至少两行正文），实际 {} 行",
            lines.len()
        );
    }

    /// 极端窄（连「列数 × 2 格」都摆不下）退回管道文本：表格形状没了，但内容
    /// 一个不丢（砍掉尾部列会丢数据），宽度照样守住
    #[test]
    fn table_falls_back_to_pipes_when_too_narrow() {
        let rows: Vec<Vec<String>> = (0..3)
            .map(|ri| (0..11).map(|ci| format!("r{ri}c{ci}")).collect())
            .collect();
        let width = 20;
        let lines = render_table(&rows, &[], width);
        let text = lines
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains('|'), "应退回管道文本：\n{text}");
        assert!(!text.contains('━'), "摆不下就不该再画表格线：\n{text}");
        for line in &lines {
            assert!(
                line.width() <= width,
                "越界 {} > {width}: {:?}",
                line.width(),
                line.to_string()
            );
        }
        for ri in 0..3 {
            for ci in 0..11 {
                let cell = format!("r{ri}c{ci}");
                assert!(text.contains(&cell), "内容不丢：缺 {cell}\n{text}");
            }
        }
    }
}
