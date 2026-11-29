//! 提问区 — ask_user 的底部面板（逐题选择）
//!
//! 贴在输入框的位置（屏幕底部），不遮挡上方的对话历史（对标 Claude
//! Code：提问出现在底部、历史照读）。面板高度按内容定、上限约占屏 2/3，
//! 宽度铺满，选项多时按光标开窗。
//!
//! 对齐成熟 agent 的呈现：每题一个 header 徽标 + 问题 + 可选 detail（辅助
//! 文本）；选项之外自动追加一个「其它…」项（自由文本，模型不必写）；
//! 多选时选项带 [x]/[ ] 勾选标记；非阻塞提问显示自动解决倒计时。
//!
//! 选项的描述是「选这个的后果」，必须看得全：放得下就接在标签后，放不下就
//! 整段缩进到标签下方按内容宽折行（一个选项占多行）；只有窄到一行放不下一个
//! 短语时才退成单行省略号，始终保住标签。列表区因此按「整项」开窗——露出半
//! 个选项（半句描述）看上去就是描述被砍掉，正是这里要消灭的样子。
//!
//! 问句行与 detail 同样不截断：放不下就折行（续行缩进到问句列）。面板高度
//! 不够时先保这几段固定行，列表按整项开窗让位给它们，窄到极点时列表整块让给
//! 溢出提示——问句是「在答什么」，比列表更不该丢。
//!
//! 「其它…」自由文本是可折行的输入位：按面板内容宽度软折行、面板随之
//! 长高，超出行数上限时开窗保光标可见。输入态把真实终端光标落在**光标所在
//! 位置**（不是恒在末尾）——左右移动 / 中间插入时 IME 的预编辑窗口都锚在它上。
//!
//! 交互见 key_handling::handle_question_key。

use crate::app::App;
use crate::app::input::{visual_row_of, wrap_rows};
use crate::app::root::agent_comm::PendingQuestionCtx;
use crate::ui::base::text::{fill_bg, fmt_elapsed, split_width, truncate_width};
use crate::ui::base::theme;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};
use unicode_width::UnicodeWidthStr;
use wem_protocol::wire::agent::event::{QuestionOption, UserQuestion};

/// 「其它…」项前缀「 ✎ 其它… 」的显示宽度：自由文本折行续行缩进到此列，
/// 光标列也从这一列起算
const OTHER_PREFIX_W: usize = 9;

/// 选项行前缀的分列账：光标标 3 列（单选 ▸ / 空白）+ 勾选标 2 列（多选）+
/// 序号 4 列（两位右对齐 + 两空格）。续行与下移的描述行都缩进到标签列
const OPTION_CURSOR_W: usize = 3;
const OPTION_CHECK_W: usize = 2;
const OPTION_NUM_W: usize = 4;

/// 描述折行每行的最小可读列宽：再窄一行放不下一个短语，折出来全是碎句，
/// 这时退成单行省略号（标签优先）
const DESC_MIN_W: usize = 12;

/// 「其它」自由文本的折行宽度（内容宽 - 前缀）。渲染折行、面板高度、↑/↓ 跨行
/// 三处共用同一个数——screen 按整屏宽算出后回写进编辑位，键处理按它上下移动
pub fn free_text_width(area: Rect) -> usize {
    (area.width.saturating_sub(4) as usize)
        .saturating_sub(OTHER_PREFIX_W)
        .max(1)
}

/// 内容宽：面板左右各留 2 列余量（行首缩进与末尾缓冲）——问题行、选项与
/// 「其它」都在这个宽度里排
fn content_width(area_w: u16) -> usize {
    area_w.saturating_sub(4) as usize
}

/// 面板布局：总高度 + 列表区开窗（扁平行空间的 [start, start + shown)）+ 是否
/// 溢出。窗口恒落在清单项内部的总行数之内
struct Panel {
    height: u16,
    start: usize,
    shown: usize,
    overflow: bool,
}

/// 面板各段的行账：问句行与 detail 折好的行、每个清单项占几行（选项按排版折行、
/// 「其它」按自由文本折行数）、光标在哪个项的第几行——高度、开窗与渲染共用
/// 这一份
struct PanelRows {
    /// 问句行（header 标签 + 问句 + 多选标记），已按内容宽折好
    head: Vec<Line<'static>>,
    /// detail 段已折好的行；空白 detail 不占行，故可能为空
    detail: Vec<Line<'static>>,
    /// 选项排版（渲染取标签 / 描述折好的行）
    layouts: Vec<OptionLayout>,
    /// 每项占的行数：选项在前、「其它」最后
    heights: Vec<usize>,
    cursor_item: usize,
    cursor_row: usize,
}

impl PanelRows {
    /// 列表区之外的行数（问句 + detail）；上下边框与键位行另算
    fn body_rows(&self) -> usize {
        self.head.len() + self.detail.len()
    }
}

/// 一个选项的排版：标签按可用宽度折行；描述放得下就整段接在标签后（不折行），
/// 放不下就整段缩进到标签下方按内容宽折行
struct OptionLayout {
    label: Vec<String>,
    desc: Vec<String>,
    /// 描述接在标签首行之后（true 时 desc 恒为一行、label 恒为一行）
    desc_inline: bool,
}

impl OptionLayout {
    fn height(&self) -> usize {
        self.label.len() + if self.desc_inline { 0 } else { self.desc.len() }
    }
}

/// 选项标签色：光标行加粗（配整行浅色底），其余正文色
fn option_style(at_cursor: bool) -> Style {
    if at_cursor {
        Style::default()
            .fg(theme::text())
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme::text())
    }
}

/// 描述色：光标项的描述稍亮，其余压暗
fn desc_style(at_cursor: bool) -> Style {
    Style::default().fg(if at_cursor {
        theme::inactive()
    } else {
        theme::subtle()
    })
}

/// detail 行是否真的会渲染（空白串不占行）——布局与渲染共用同一判据，否则
/// 布局会为一个不渲染的 detail 预留行，面板底部多出一条空行
fn has_detail(q: &UserQuestion) -> bool {
    q.detail.as_ref().is_some_and(|d| !d.trim().is_empty())
}

/// 选项行首的前缀：光标标（单选 ▸ / 空白）+ 勾选标（多选 ☑/☐）+ 序号（右对齐
/// 两位，十项以上也对得齐）
fn option_prefix(
    question: &UserQuestion,
    idx: usize,
    selected: &[usize],
    at_cursor: bool,
) -> Vec<Span<'static>> {
    let mut spans = vec![if !question.multi_select && at_cursor {
        Span::styled(" ▸ ", Style::default().fg(theme::accent()))
    } else {
        Span::raw("   ")
    }];
    if question.multi_select {
        spans.push(if selected.contains(&idx) {
            Span::styled("☑ ", Style::default().fg(theme::accent()))
        } else {
            Span::styled("☐ ", Style::default().fg(theme::subtle()))
        });
    }
    spans.push(Span::styled(
        format!("{:>2}  ", idx + 1),
        Style::default().fg(theme::subtle()),
    ));
    spans
}

/// 选项行的前缀列数：光标标 + 勾选标（多选）+ 序号
fn option_prefix_w(question: &UserQuestion) -> usize {
    OPTION_CURSOR_W
        + if question.multi_select {
            OPTION_CHECK_W
        } else {
            0
        }
        + OPTION_NUM_W
}

/// 换行压成空格：协议里的标签 / 描述是单行文本，换行在 span 里渲染不出来
fn flatten_newlines(s: &str) -> String {
    s.replace('\n', " ")
}

/// 问句行：header 作淡色标签、问句正文色；问句放不下就折行，续行缩进到问句列。
/// 多选标记接在问句末尾，放不下就自己占一行——问句与标记都不许丢字
fn head_lines(question: &UserQuestion, picked: usize, content_w: usize) -> Vec<Line<'static>> {
    let badge = format!(" {} ", question.header);
    let q_col = badge.width() + 1; // badge 之后还有一个空格
    let q_w = content_w.saturating_sub(q_col).max(1);
    let mut chunks = split_width(&flatten_newlines(&question.question), q_w, usize::MAX);
    if chunks.is_empty() {
        // 空问句也要占一行——否则连 header 标签一起消失
        chunks.push(String::new());
    }
    let badge_style = Style::default()
        .fg(theme::accent())
        .add_modifier(Modifier::BOLD);
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(chunks.len() + 1);
    for (i, chunk) in chunks.into_iter().enumerate() {
        let mut spans = Vec::new();
        if i == 0 {
            spans.push(Span::styled(badge.clone(), badge_style));
            spans.push(Span::raw(" "));
        } else {
            spans.push(Span::raw(" ".repeat(q_col)));
        }
        spans.push(Span::styled(chunk, Style::default().fg(theme::text())));
        lines.push(Line::from(spans));
    }

    let mut tail: Vec<Span<'static>> = Vec::new();
    if question.multi_select {
        tail.push(Span::styled(
            "（可多选）",
            Style::default().fg(theme::subtle()),
        ));
        // 多选没有「当前项即答案」这层暗示，勾了几项必须看得见
        if picked > 0 {
            tail.push(Span::styled(
                format!(" 已选 {picked} 项"),
                Style::default().fg(theme::accent()),
            ));
        }
    }
    if !tail.is_empty() {
        let tail_w: usize = tail.iter().map(Span::width).sum();
        let last_w = lines.last().map(Line::width).unwrap_or_default();
        if last_w + tail_w <= content_w {
            lines
                .last_mut()
                .expect("问句已至少占一行（空问句也补了一行）")
                .spans
                .extend(tail);
        } else {
            let mut spans = vec![Span::raw(" ".repeat(q_col))];
            spans.extend(tail);
            lines.push(Line::from(spans));
        }
    }
    lines
}

/// detail 段：dim 斜体，缩进 3 列（贴齐问句正文的缩进），放不下就折行。空白 detail
/// 不调用（判据见 has_detail）
fn detail_lines(detail: &str, content_w: usize) -> Vec<Line<'static>> {
    let w = content_w.saturating_sub(3).max(1);
    let style = Style::default()
        .fg(theme::subtle())
        .add_modifier(Modifier::ITALIC);
    split_width(&flatten_newlines(detail), w, usize::MAX)
        .into_iter()
        .map(|chunk| Line::from(vec![Span::raw("   "), Span::styled(chunk, style)]))
        .collect()
}

/// 一个选项怎么排：标签放得下就一行；描述放得下就整段接在标签后，否则整段
/// 缩进到标签下方按内容宽折行。渲染与高度计算都取自这一份
fn option_layout(question: &UserQuestion, content_w: usize, opt: &QuestionOption) -> OptionLayout {
    let prefix_w = option_prefix_w(question);
    let label_w = content_w.saturating_sub(prefix_w).max(1);
    let mut label = split_width(&flatten_newlines(&opt.label), label_w, usize::MAX);
    if label.is_empty() {
        // 空标签也要占一行，否则这一项在清单里消失
        label.push(String::new());
    }

    let desc = flatten_newlines(&opt.description);
    if desc.trim().is_empty() {
        return OptionLayout {
            label,
            desc: Vec::new(),
            desc_inline: false,
        };
    }

    // 接在标签后：首行余下的列数要装得下整段描述（装不下就下移，不在这里折
    // ——半个描述挤在标签后面比整段挪到下面难读）
    let inline_budget = content_w.saturating_sub(prefix_w + label[0].width() + 2);
    if label.len() == 1 && desc.width() <= inline_budget {
        return OptionLayout {
            label,
            desc: vec![desc],
            desc_inline: true,
        };
    }

    // 缩进到标签下方：整段交给内容宽；窄到一行放不下一个短语时只给一行省略号
    let desc_w = content_w.saturating_sub(prefix_w);
    let desc = if desc_w < DESC_MIN_W {
        vec![truncate_width(&desc, desc_w)]
    } else {
        split_width(&desc, desc_w, usize::MAX)
    };
    OptionLayout {
        label,
        desc,
        desc_inline: false,
    }
}

/// 当前题的行账：问句行 / detail / 清单项各占几行，光标在哪一项的哪一行
fn panel_rows(q: &PendingQuestionCtx, question: &UserQuestion, area: Rect) -> PanelRows {
    let content_w = content_width(area.width);
    let layouts: Vec<OptionLayout> = question
        .options
        .iter()
        .map(|o| option_layout(question, content_w, o))
        .collect();
    let mut heights: Vec<usize> = layouts.iter().map(OptionLayout::height).collect();

    let n_opts = question.options.len();
    let (other_h, cursor_row) = if q.typing {
        let free = q.custom.get(q.current).and_then(|c| c.as_ref());
        let text = free.map(|f| f.text.as_str()).unwrap_or("");
        let rows = wrap_rows(text, free_text_width(area));
        let cursor_row = free
            .map(|f| visual_row_of(&rows, f.cursor))
            .unwrap_or_default();
        (rows.len(), cursor_row)
    } else {
        (1, 0)
    };
    heights.push(other_h);
    // 光标行只在输入态、且光标停在「其它」块里时才有意义
    let cursor_row = if q.typing && q.cursor >= n_opts {
        cursor_row
    } else {
        0
    };
    let picked = q.selected.get(q.current).map_or(0, |s| s.len());
    let detail = if has_detail(question) {
        detail_lines(question.detail.as_deref().unwrap_or(""), content_w)
    } else {
        Vec::new()
    };
    PanelRows {
        head: head_lines(question, picked, content_w),
        detail,
        layouts,
        heights,
        cursor_item: q.cursor.min(n_opts),
        cursor_row,
    }
}

/// 列表区开窗：光标项贴窗口底、往上补满，余下的往下补（所有项都只有一行时，
/// 与逐行开窗的结果完全一致）。窗口两端都落在项边界上——半个选项（半句描述）
/// 看上去就是「描述被截断」，正是要消灭的样子。只有光标项自身比预算还高时才
/// 截它一个，并且保住光标那一行
fn window(
    heights: &[usize],
    cursor_item: usize,
    cursor_row: usize,
    budget: usize,
) -> (usize, usize) {
    if heights.is_empty() || budget == 0 {
        return (0, 0);
    }
    // 每项首行的扁平行号
    let starts: Vec<usize> = heights
        .iter()
        .scan(0usize, |acc, h| {
            let s = *acc;
            *acc += h;
            Some(s)
        })
        .collect();
    let begin = starts[cursor_item];
    let end = begin + heights[cursor_item];
    if heights[cursor_item] > budget {
        // 光标项自己装不下：从它内部取一窗，光标行落在窗口内的最后一行
        let skip = (cursor_row + 1).saturating_sub(budget);
        let start = begin + skip;
        return (start, budget.min(end - start));
    }
    let mut first = cursor_item;
    let mut used = heights[cursor_item];
    while first > 0 && used + heights[first - 1] <= budget {
        first -= 1;
        used += heights[first];
    }
    let mut last = cursor_item + 1;
    while last < heights.len() && used + heights[last] <= budget {
        used += heights[last];
        last += 1;
    }
    (starts[first], used)
}

/// 面板布局计算：固定行（上下边框 2 + 键位行 1 + 问句与 detail 的 body_rows 行）
/// + 列表区开窗的行数（必要时再留 1 行溢出提示）。上限 = 屏高 2/3
fn compute_layout(
    area_h: u16,
    heights: &[usize],
    cursor_item: usize,
    cursor_row: usize,
    body_rows: usize,
) -> Panel {
    let fixed = 3 + body_rows;
    let max_h = usize::from((area_h * 2 / 3).min(area_h));
    let budget = max_h.saturating_sub(fixed);
    let total: usize = heights.iter().sum();
    let (start, shown, overflow) = if total <= budget {
        (0, total, false)
    } else {
        // 留 1 行给溢出提示；预算为 0（极小终端）时不强塞
        let (s, n) = window(heights, cursor_item, cursor_row, budget.saturating_sub(1));
        (s, n, true)
    };
    let height = (fixed + shown + usize::from(overflow)).min(usize::from(area_h));
    Panel {
        height: height as u16,
        start,
        shown,
        overflow,
    }
}

/// 当前题的面板尺寸与行账（height 与 render 同源）。area 的高度按整屏算——
/// 布局拿面板自身高度去算会把选项预算压成 0、只剩问题行（曾因此看不到选项）
fn panel_metrics(app: &App, area: Rect) -> Option<(Panel, PanelRows, &UserQuestion)> {
    let q = app.agent.pending_question.as_ref()?;
    let question = q.questions.get(q.current)?;
    let rows = panel_rows(q, question, area);
    let panel = compute_layout(
        area.height,
        &rows.heights,
        rows.cursor_item,
        rows.cursor_row,
        rows.body_rows(),
    );
    Some((panel, rows, question))
}

/// 底部面板高度（screen 分配这一块；输入框在此期间让位）
pub fn height(app: &App, area: Rect) -> u16 {
    panel_metrics(app, area)
        .map(|(p, ..)| p.height)
        .unwrap_or(0)
}

/// 渲染提问底部面板（由 screen 在 WaitingQuestion 阶段调，区域在底部）。
/// full_h 是整屏高度（布局与 height() 同源，见 panel_metrics 的说明）
pub fn render(f: &mut Frame, area: Rect, full_h: u16, app: &mut App) {
    if area.height == 0 {
        return;
    }
    // 折行宽度回写到当前题的编辑位（与 screen 回写 input.wrap_width 同口径）：
    // ↑/↓ 跨行导航与渲染共用这一个宽度，两处才不会各折各的
    let text_w = free_text_width(area);
    if let Some(q) = app.agent.pending_question.as_mut() {
        let cur = q.current;
        if let Some(Some(ft)) = q.custom.get_mut(cur) {
            ft.wrap_w = text_w;
        }
    }
    // 行构建全部在只读借用里完成，光标落点一并算出；出作用域后再写回
    // app.cursor_pos（输入态才给——IME 预编辑窗口锚在真实光标上）
    let (title, lines, cursor) = {
        let full = Rect {
            height: full_h,
            ..area
        };
        let Some((panel, rows, question)) = panel_metrics(app, full) else {
            return;
        };
        let q = app
            .agent
            .pending_question
            .as_ref()
            .expect("panel_metrics 已确认存在");
        let n_opts = question.options.len();
        let prefix_w = option_prefix_w(question);
        let typing = q.typing;
        // 未答题数：标题与「再次提交」键位行都要报它——还有题没答时用户看不出来，
        // 容易把半份答案发出去
        let unanswered = q.unanswered_count();
        let free = q.custom.get(q.current).and_then(|c| c.as_ref());
        let text = free.map(|f| f.text.as_str()).unwrap_or("");
        // 折行分段与光标落点都取自编辑位（wrap_w 已在本函数开头写好）
        let segs = if typing {
            free.map(|f| f.segments()).unwrap_or_default()
        } else {
            Vec::new()
        };
        let (cursor_seg, cursor_col) = free
            .filter(|_| typing)
            .map(|f| f.cursor_cell())
            .unwrap_or((0, 0));
        let selected = q.selected.get(q.current).cloned().unwrap_or_default();

        let mut lines: Vec<Line<'static>> = Vec::new();
        // 问句行与 detail 已按内容宽折好（见 panel_rows），高度账与这里用的是同一份
        lines.extend(rows.head.iter().cloned());
        lines.extend(rows.detail.iter().cloned());

        // 列表区按 panel 里的开窗渲染（窗口两端落在项边界上，见 window）。
        // 输入态光标落在「其它」块的第 cursor_seg 折行上，保证正在编辑的那一行可见
        let mut cursor_pos: Option<(u16, u16)> = None;
        let window_end = panel.start + panel.shown;
        let mut item = 0usize;
        let mut item_begin = 0usize;
        for line in panel.start..window_end {
            // 扁平行号 → 所在清单项 + 项内行号（每项至少占一行）
            while line >= item_begin + rows.heights[item] {
                item_begin += rows.heights[item];
                item += 1;
            }
            let sub = line - item_begin;
            let item_end = item_begin + rows.heights[item];
            // 窗口压掉了该项的下半截（只有光标项自身比预算还高时才会）：末行补
            // 省略号，免得半句描述看着像被砍掉
            let cut_below = line + 1 == window_end && line + 1 < item_end;
            if item < n_opts {
                let layout = &rows.layouts[item];
                let at_cursor = item == q.cursor;
                let mut spans = if sub == 0 {
                    // 首行：左缘 ▸ 标光标（单选）、☑/☐ 标勾选态（多选）、序号
                    // 右对齐成两列压暗，标签正文色，描述放得下就接在后面
                    let mut s = option_prefix(question, item, &selected, at_cursor);
                    s.push(Span::styled(
                        layout.label[0].clone(),
                        option_style(at_cursor),
                    ));
                    if layout.desc_inline {
                        s.push(Span::styled(
                            format!("  {}", layout.desc[0]),
                            desc_style(at_cursor),
                        ));
                    }
                    s
                } else {
                    // 续行：标签续行与下移的描述行都缩进到标签列
                    let (chunk, style) = if sub < layout.label.len() {
                        (layout.label[sub].as_str(), option_style(at_cursor))
                    } else {
                        (
                            layout.desc[sub - layout.label.len()].as_str(),
                            desc_style(at_cursor),
                        )
                    };
                    vec![
                        Span::raw(" ".repeat(prefix_w)),
                        Span::styled(chunk.to_string(), style),
                    ]
                };
                if cut_below {
                    spans.push(Span::styled(" …", Style::default().fg(theme::subtle())));
                }
                let mut l = Line::from(spans);
                if at_cursor {
                    fill_bg(&mut l, area.width as usize, theme::surface_raised());
                }
                lines.push(l);
            } else {
                // 「其它…」项；上方还有被省略的行（块被开窗截头）：首行前端加省略号
                let hidden_above = line == panel.start && sub > 0;
                if typing {
                    // 输入态：逐折行渲染。首行前缀「 ✎ 其它… 」，续行缩进到
                    // 文本列；光标所在段落真实终端光标（见下方 cursor_pos）
                    let mut spans = Vec::new();
                    spans.push(if sub == 0 {
                        Span::styled(" ✎ 其它… ".to_string(), option_style(true))
                    } else if hidden_above {
                        // 缩进末位换成省略号：占位同宽，文本仍对齐到文本列
                        Span::styled(
                            "        …".to_string(),
                            Style::default().fg(theme::subtle()),
                        )
                    } else {
                        Span::raw(" ".repeat(OTHER_PREFIX_W))
                    });
                    // 输入态必有编辑位（进输入态时建的）；万一没有就画一段空行
                    let (s, e) = segs.get(sub).copied().unwrap_or((0, 0));
                    spans.push(Span::styled(
                        text[s..e].to_string(),
                        Style::default()
                            .fg(theme::select_fg())
                            .add_modifier(Modifier::BOLD),
                    ));
                    // 光标所在段：真实光标落在「前缀 + 段内显示列」处
                    if sub == cursor_seg {
                        let x = area.x + (OTHER_PREFIX_W + cursor_col) as u16;
                        let y = area.y + 1 + lines.len() as u16;
                        cursor_pos = Some((x, y));
                    }
                    if cut_below {
                        spans.push(Span::styled(" …", Style::default().fg(theme::subtle())));
                    }
                    lines.push(Line::from(spans));
                } else {
                    // 选项态：1 行预览（光标行浅色底；有内容则尾部预览）
                    let at_cursor = q.cursor == n_opts;
                    let mut spans = vec![
                        if at_cursor {
                            Span::styled(" ▸ ", Style::default().fg(theme::accent()))
                        } else {
                            Span::raw("   ")
                        },
                        Span::styled(
                            "✎ 其它…",
                            Style::default()
                                .fg(if at_cursor {
                                    theme::text()
                                } else {
                                    theme::inactive()
                                })
                                .add_modifier(if at_cursor {
                                    Modifier::BOLD
                                } else {
                                    Modifier::empty()
                                }),
                        ),
                    ];
                    if !text.is_empty() {
                        spans.push(Span::styled(
                            format!(" {}", truncate_width(text, text_w)),
                            Style::default().fg(theme::subtle()),
                        ));
                    }
                    let mut l = Line::from(spans);
                    if at_cursor {
                        fill_bg(&mut l, area.width as usize, theme::surface_raised());
                    }
                    lines.push(l);
                }
            }
        }
        if panel.overflow {
            lines.push(Line::from(Span::styled(
                // 项数 = 选项 + 「其它」那一项（不含「其它」折成的多行）
                format!(" … 共 {} 项，当前第 {} 项", n_opts + 1, q.cursor + 1),
                Style::default().fg(theme::subtle()),
            )));
        }

        // 键位行（与提示表同源）：已作答待发时只报「正在提交」；输入态给
        // 「回车提交 / Esc 返回」，选项态给选择 / 确认 / 跳过（多选补勾选）；
        // 末尾按需接自动解决倒计时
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
                Style::default().fg(theme::subtle()),
            ));
        };
        if q.submitted.is_some() {
            // 面板存续到发送完成（成功才消失、失败退回作答态）；这期间不接受编辑
            hint.push(Span::styled(
                " 正在提交…",
                Style::default()
                    .fg(theme::warning())
                    .add_modifier(Modifier::BOLD),
            ));
        } else if q.confirm_armed {
            // 最后一题按过一次 Enter：答案已锁定，再按一次才发出去；还有题没答就在
            // 键位说明里报数，别让用户以为这就是全部答案
            let desc = if unanswered > 0 {
                format!("再次提交（{unanswered} 题未答）")
            } else {
                "再次提交".to_string()
            };
            push("Enter", &desc, theme::success());
            let (k, d) = crate::ui::shell::hints::QUESTION_BACK;
            push(k, d, theme::error());
        } else if typing {
            let (k, d) = crate::ui::shell::hints::QUESTION_EDIT;
            push(k, d, theme::accent());
            let (k, d) = crate::ui::shell::hints::QUESTION_SUBMIT;
            push(k, d, theme::success());
            let (k, d) = crate::ui::shell::hints::QUESTION_BACK;
            push(k, d, theme::error());
        } else {
            let (k1, d1) = crate::ui::shell::hints::QUESTION_SELECT;
            push(k1, d1, theme::accent());
            if question.multi_select {
                let (k, d) = crate::ui::shell::hints::QUESTION_TOGGLE;
                push(k, d, theme::accent());
            }
            if q.questions.len() > 1 {
                let (k, d) = crate::ui::shell::hints::QUESTION_SWITCH;
                push(k, d, theme::accent());
            }
            let (k2, d2) = crate::ui::shell::hints::QUESTION_CONFIRM;
            push(k2, d2, theme::success());
            let (k3, d3) = crate::ui::shell::hints::QUESTION_SKIP;
            push(k3, d3, theme::error());
        }
        lines.push(Line::from(hint));

        // 顶部标题给「问题进度 + 自动解决倒计时」；倒计时放在标题而不是键位行，
        // 键位行只讲操作。上下两条细线（与输入框同款），面板贴底部
        let countdown = q
            .auto_resolve_at
            .filter(|_| !q.interacted)
            .and_then(|at| at.checked_duration_since(std::time::Instant::now()))
            .map(|rem| format!(" · ⏳ {} 后自动继续", fmt_countdown(rem)))
            .unwrap_or_default();
        // 未答题数只报给用户看，k=0 不占位
        let unanswered_note = if unanswered > 0 {
            format!(" · 未答 {unanswered}")
        } else {
            String::new()
        };
        let title = Line::from(Span::styled(
            format!(
                " 提问 · 第 {}/{} 问{unanswered_note}{countdown} ",
                q.current + 1,
                q.questions.len()
            ),
            Style::default()
                .fg(theme::accent())
                .add_modifier(Modifier::BOLD),
        ));
        (title, lines, cursor_pos)
    };

    let block = Block::default()
        .title(title)
        .borders(Borders::TOP | Borders::BOTTOM)
        .border_style(Style::default().fg(theme::subtle()));
    f.render_widget(Paragraph::new(lines).block(block), area);

    // 输入态给真实终端光标（钳到面板内，防越界）
    if let Some((x, y)) = cursor {
        let x = x.min(area.x + area.width.saturating_sub(1));
        let y = y.min(area.y + area.height.saturating_sub(1));
        app.cursor_pos = Some((x, y));
    }
}

/// 倒计时：剩余时间向上取整到秒（不足 1 秒也要说「1s」，不能说「0s 后继续」），
/// 取整后交给工具卡同一份短格式——同一个量只有一种写法
fn fmt_countdown(d: std::time::Duration) -> String {
    let secs = d.as_secs().saturating_add(u64::from(d.subsec_nanos() > 0));
    fmt_elapsed(std::time::Duration::from_secs(secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 画一帧（面板贴底、只占它自己那几行），返回面板区每一行的文本
    fn render_rows(app: &mut App, w: u16, h: u16) -> Vec<String> {
        let full = Rect::new(0, 0, w, h);
        let panel_h = height(app, full);
        let area = Rect::new(0, h - panel_h, w, panel_h);
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(w, h)).unwrap();
        term.draw(|f| render(f, area, h, app)).unwrap();
        let buf = term.backend().buffer();
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect()
    }

    /// 整屏文本去掉空白（换行与缩进都不算内容：折行前后应当是同一串字）
    fn render_flat(app: &mut App, w: u16, h: u16) -> String {
        render_rows(app, w, h)
            .concat()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect()
    }

    /// 单题样本：给定问句、detail 与选项（标签, 描述），光标在第 0 项
    fn single_question(
        question: &str,
        detail: Option<&str>,
        options: Vec<(&str, &str)>,
    ) -> PendingQuestionCtx {
        PendingQuestionCtx {
            questions: vec![UserQuestion {
                id: "q1".into(),
                header: "范围".into(),
                question: question.into(),
                detail: detail.map(Into::into),
                options: options
                    .into_iter()
                    .map(|(label, description)| QuestionOption {
                        label: label.into(),
                        description: description.into(),
                    })
                    .collect(),
                multi_select: false,
            }],
            current: 0,
            cursor: 0,
            selected: vec![Vec::new()],
            custom: vec![None],
            typing: false,
            auto_resolution_ms: None,
            auto_resolve_at: None,
            interacted: true,
            submitted: None,
            confirm_armed: false,
        }
    }

    /// 布局：少量选项全展开；多选项开窗 + 溢出提示；高度封顶 2/3 屏
    #[test]
    fn layout_expands_small_and_windows_large() {
        // 2 选项 + 「其它」；body_rows = 1（只有问句行，无 detail）
        let few = compute_layout(40, &[1, 1, 1], 0, 0, 1);
        assert!(!few.overflow);
        assert_eq!(few.shown, 3);
        assert_eq!(few.height, 7, "固定 4 + 3 列表项");

        let many = compute_layout(40, &[1; 31], 0, 0, 1);
        assert!(many.overflow, "31 项放不下");
        assert!(many.height <= 40 * 2 / 3, "高度封顶 2/3 屏");
        assert!(many.shown >= 1);
    }

    /// detail 多占一行；极小终端不越界
    #[test]
    fn layout_accounts_detail_and_fits() {
        let with_detail = compute_layout(40, &[1, 1, 1], 0, 0, 2);
        assert_eq!(with_detail.height, 8, "固定 5（含 detail）+ 3 列表项");
        for h in 1..12u16 {
            let p = compute_layout(h, &[1; 7], 0, 0, 2);
            assert!(p.height <= h, "屏高 {h} 时面板高 {} 越界", p.height);
        }
    }

    /// 选项占多行时按「整项」开窗：屏高 12 的列表预算 4 行，溢出时再让 1 行给
    /// 提示 —— 窗口两端都落在项边界上，不露半个选项
    #[test]
    fn layout_windows_by_whole_options() {
        let p = compute_layout(12, &[1, 3, 1], 1, 0, 1);
        assert!(p.overflow);
        assert_eq!(
            (p.start, p.shown),
            (1, 3),
            "光标项 3 行整块显示，前一项进不来"
        );
        assert_eq!(p.height, 8, "固定 4 + 3 行 + 1 行溢出提示");

        let p = compute_layout(12, &[1, 2, 2], 1, 0, 1);
        assert_eq!((p.start, p.shown), (0, 3), "1 + 2 正好装满预算");
    }

    /// 光标所在的选项恒在窗口内（否则光标停在看不见的地方）
    #[test]
    fn cursor_option_is_always_inside_the_window() {
        let heights = [1usize, 3, 1, 2, 1];
        for area_h in 9..24u16 {
            for cursor in 0..heights.len() {
                let p = compute_layout(area_h, &heights, cursor, 0, 1);
                let begin: usize = heights[..cursor].iter().sum();
                let end = begin + heights[cursor];
                assert!(
                    begin >= p.start && begin < p.start + p.shown,
                    "屏高 {area_h}、光标 {cursor}：窗口 [{}, {}) 没露光标项首行 {begin}",
                    p.start,
                    p.start + p.shown
                );
                if heights[cursor] <= p.shown {
                    assert!(end <= p.start + p.shown, "光标项装得下却没露全");
                }
            }
        }
    }

    /// 光标项自己比预算还高（「其它」里的长自由文本）：只截它一个，光标那一行
    /// 必须落在窗口内
    #[test]
    fn oversized_cursor_item_keeps_the_cursor_row_visible() {
        let heights = [1usize, 1, 12];
        let p = compute_layout(12, &heights, 2, 9, 1);
        assert_eq!(p.shown, 3, "列表预算 3 行");
        let block_begin: usize = heights[..2].iter().sum();
        let cursor_line = block_begin + 9;
        assert!(
            p.start <= cursor_line && cursor_line < p.start + p.shown,
            "光标行 {cursor_line} 不在窗口 [{}, {}) 内",
            p.start,
            p.start + p.shown
        );
    }

    /// 自由文本折行分段（字节区间）：短文本一段、长文本按显示宽度切、空文本一段
    #[test]
    fn free_text_wraps_by_display_width() {
        use crate::app::root::agent_comm::FreeText;
        let mk = |t: &str, w: usize| FreeText {
            text: t.into(),
            cursor: t.len(),
            wrap_w: w,
        };
        assert_eq!(mk("short", 11).segments(), vec![(0, 5)], "装得下：一段");
        assert_eq!(
            mk("abcdefghijklmnop", 11).segments(),
            vec![(0, 11), (11, 16)],
            "宽 11 折成两段"
        );
        assert_eq!(mk("", 11).segments(), vec![(0, 0)], "空文本占一段");
        // 中文占 2 列：11 列容 5 个汉字（10 列），第 6 个折行
        assert_eq!(
            mk("一二三四五六", 11).segments(),
            vec![(0, 15), (15, 18)],
            "中文按显示宽度折"
        );
    }

    /// 自由文本折行后「其它」块占多行，面板随之长高（不截断整段）
    #[test]
    fn other_block_grows_panel() {
        let one = compute_layout(40, &[1, 1, 1], 0, 0, 1);
        let three = compute_layout(40, &[1, 1, 3], 0, 0, 1);
        assert_eq!(one.height, 7);
        assert_eq!(three.height, 9, "「其它」3 行 → 面板高 +2");
    }

    /// 长描述（超过 80 字）整段渲染出来：折行不丢字，拼起来与原文相等
    #[tokio::test]
    async fn long_option_description_wraps_instead_of_truncating() {
        let desc = "选这一项会改动全部三个 crate，改完先跑全量回归再合并，出问题就回滚到上一个版本"
            .repeat(3);
        assert!(desc.chars().count() > 80, "样本要超过 80 字");

        let mut app = crate::tests::test_app().await;
        app.agent.pending_question = Some(single_question(
            "改动应用在什么范围？",
            None,
            vec![("全部", desc.as_str()), ("只 TUI", "只动一个 crate")],
        ));

        let flat = render_flat(&mut app, 80, 24);
        let expect: String = desc.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(flat.contains(&expect), "描述折行后被丢掉一截: {flat}");
    }

    /// 窄终端（40 列）：描述整段缩进到标签下方折行，不挤在标签后、也不截断
    #[tokio::test]
    async fn narrow_terminal_moves_description_below_the_label() {
        let desc = "只动 crates/wem-tui，不动协议与 daemon";
        let mut app = crate::tests::test_app().await;
        app.agent.pending_question = Some(single_question(
            "改动应用在什么范围？",
            None,
            vec![("全部", desc)],
        ));

        // 40 列：内容宽 36、前缀 7 列、标签 4 列 → 标签后只剩 23 列，放不下 38 列的描述
        // 宽字符占两格（第二格是空格占位），逐行比文本前先去掉空白
        let rows: Vec<String> = render_rows(&mut app, 40, 20)
            .iter()
            .map(|r| r.chars().filter(|c| !c.is_whitespace()).collect())
            .collect();
        let label_row = rows
            .iter()
            .position(|r| r.contains("全部"))
            .expect("标签行");
        assert!(
            !rows[label_row].contains("只动"),
            "描述不该挤在标签后: {:?}",
            rows[label_row]
        );
        assert!(
            rows[label_row + 1].contains("只动"),
            "描述缩进到标签下方: {rows:?}"
        );
        let flat: String = rows.concat();
        let expect: String = desc.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(flat.contains(&expect), "窄终端下描述仍要看得全: {flat}");
    }

    /// 极窄终端（10..=40 列）逐宽度渲染：不 panic、不越界。窄到极点时先保问句
    /// （它不再截断），列表被压到 0 行、由溢出提示交代还有几项——列表开窗本身
    /// 另由 cursor_option_is_always_inside_the_window 覆盖
    #[tokio::test]
    async fn narrow_widths_render_without_panic() {
        let question = "改动应用在什么范围？";
        let long = "这一项的描述很长，窄终端下会折成很多行".repeat(3);
        for w in 10..=40u16 {
            let mut app = crate::tests::test_app().await;
            app.agent.pending_question = Some(single_question(
                question,
                None,
                vec![("全部", long.as_str()), ("只 TUI", "只动一个 crate")],
            ));
            assert!(
                height(&app, Rect::new(0, 0, w, 16)) <= 16,
                "{w} 列时面板越界"
            );
            let flat = render_flat(&mut app, w, 16);
            assert!(flat.contains(question), "{w} 列时问句丢字: {flat}");
        }
    }

    /// 长问句（>80 字）与长 detail（>200 字）折行后整段可见：拼起来与原文相等；
    /// 80 列与 40 列都试一遍（窄宽度下面板高度不越界、不 panic）
    #[tokio::test]
    async fn long_question_and_detail_wrap_instead_of_truncating() {
        let question = "这个改动要应用在什么范围、要不要动协议层、是否连带更新文档".repeat(4);
        let detail = format!(
            "补充说明：{}",
            "只动 crates/wem-tui，不动协议与 daemon，改完跑全量回归。".repeat(6)
        );
        assert!(question.chars().count() > 80, "样本问句要超过 80 字");
        assert!(detail.chars().count() > 200, "样本 detail 要超过 200 字");
        let want_q: String = question.chars().filter(|c| !c.is_whitespace()).collect();
        let want_detail: String = detail.chars().filter(|c| !c.is_whitespace()).collect();

        for (w, h) in [(80u16, 40u16), (40, 40)] {
            let mut app = crate::tests::test_app().await;
            app.agent.pending_question = Some(single_question(
                &question,
                Some(&detail),
                vec![("全部", "含测试")],
            ));
            assert!(
                height(&app, Rect::new(0, 0, w, h)) <= h,
                "{w} 列时面板高度越界"
            );
            let flat = render_flat(&mut app, w, h);
            assert!(flat.contains(&want_q), "{w} 列时问句丢字: {flat}");
            assert!(flat.contains(&want_detail), "{w} 列时 detail 丢字: {flat}");
        }
    }

    /// 选项行样式：多选勾选态用 ☑/☐（不再是 [x] 方括号），序号压暗、
    /// 描述保留在标签后
    #[tokio::test]
    async fn option_rows_use_check_marks_and_quiet_numbers() {
        let mut app = crate::tests::test_app().await;
        app.agent.pending_question = Some(PendingQuestionCtx {
            questions: vec![UserQuestion {
                id: "q1".into(),
                header: "发布".into(),
                question: "提交范围？".into(),
                detail: None,
                options: vec![
                    QuestionOption {
                        label: "全部".into(),
                        description: "含测试".into(),
                    },
                    QuestionOption {
                        label: "只 TUI".into(),
                        description: String::new(),
                    },
                ],
                multi_select: true,
            }],
            current: 0,
            cursor: 1,
            selected: vec![vec![0]],
            custom: vec![None],
            typing: false,
            auto_resolution_ms: None,
            auto_resolve_at: None,
            interacted: true,
            submitted: None,
            confirm_armed: false,
        });

        let flat = render_flat(&mut app, 60, 12);
        assert!(flat.contains("☑1全部"), "已勾选项: {flat}");
        assert!(flat.contains("☐2只TUI"), "未勾选项: {flat}");
        assert!(
            !flat.contains("[x]") && !flat.contains("[ ]"),
            "方括号勾选已换掉: {flat}"
        );
        assert!(flat.contains("含测试"), "描述保留: {flat}");
        assert!(flat.contains("发布"), "header 标签: {flat}");
    }

    /// 未答题数要露在标题和「再次提交」键位行上：还有题没答时用户不该以为
    /// 按下去的就是全部答案
    #[tokio::test]
    async fn unanswered_count_shows_in_title_and_submit_hint() {
        let mut app = crate::tests::test_app().await;
        let mut ctx = crate::tests::question_ctx(); // 两题都还没答
        ctx.current = 1;
        ctx.confirm_armed = true; // 最后一题按过一次 Enter → 键位行给「再次提交」
        app.agent.pending_question = Some(ctx);

        let flat = render_flat(&mut app, 60, 12);
        assert!(flat.contains("未答2"), "标题报未答题数: {flat}");
        assert!(
            flat.contains("再次提交（2题未答）"),
            "键位行报未答题数: {flat}"
        );
    }
}
