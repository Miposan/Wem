//! Markdown 渲染 —— Parse/Render 分离 + 缓存
//!
//! parse(text) → ParsedMarkdown（宽度无关，含 syntect 高亮），缓存到 ChatEntry。
//! render_parsed(parsed, width) → Vec<Line>（宽度感知 word-wrap + 边框）。
//! resize 时只重走 render，零解析开销。

use std::sync::OnceLock;

use pulldown_cmark::{Alignment, CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use syntect::easy::HighlightLines;
use syntect::highlighting::{
    Color as SynColor, FontStyle, ScopeSelectors, StyleModifier, Theme as SyntectTheme, ThemeItem,
    ThemeSettings,
};
use syntect::parsing::SyntaxSet;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::theme;

// ─── syntect 全局 ──────────────────────────────────────────────

static SYNTAX_SET: OnceLock<SyntaxSet> = OnceLock::new();
static SYNTAX_THEME: OnceLock<SyntectTheme> = OnceLock::new();

/// 高亮护栏（对标 Codex 的输入限制）：超大块直接纯文本——syntect 的行状态机
/// 在巨型输入上会拖住流式帧，高亮换不来对应的阅读价值。增量与整块两条路径
/// 共用同一组常量，避免「流式能过、落定卡死」这类两套阈值分叉
const HL_MAX_BYTES: usize = 512 * 1024;
const HL_MAX_LINES: usize = 10_000;
const HL_MAX_LINE_LEN: usize = 4 * 1024;

fn syntax_set() -> &'static SyntaxSet {
    SYNTAX_SET.get_or_init(SyntaxSet::load_defaults_newlines)
}

/// 未命中任何 scope 的代码文字（以及运算符、标点）用这个色：比正文略灰，
/// 让着色部分跳出来
const SYNTAX_FOREGROUND: u32 = 0xC0_C5_CE;

/// 代码高亮配色表：(scope 选择器, 颜色, 是否斜体)。靠后的条目更具体，覆盖靠前的。
///
/// 色相取自 syntect 默认主题那一系的基色板（蓝给函数、绿给字符串），只把
/// 常量与数字的**芥末黄**换成橙——黄压在深灰代码底上最刺眼，也是这次换色的
/// 起因。类型名原本也在黄那一格，一并挪到青，避免换个名字继续黄。
///
/// 刻意不随界面主题切换：这份色板挑的是在六套深色底上都读得清的通用值；
/// 而 ParsedMarkdown 把高亮后的颜色随解析结果一起缓存（ChatEntry 的 OnceCell），
/// 跟着主题重建就得连缓存一起作废。真要按主题配色，那是「解析结果按主题分键」
/// 的另一件事，不是这里加个参数能办到的
const SYNTAX_PALETTE: &[(&str, u32, bool)] = &[
    ("comment", 0x65_73_7E, true),
    ("string.regexp", 0x96_B5_B4, false),
    ("string", 0xA3_BE_8C, false),
    ("constant.character.escape", 0x96_B5_B4, false),
    ("constant.numeric", 0xD0_87_70, false),
    ("constant", 0xD0_87_70, false),
    ("keyword", 0xB4_8E_AD, false),
    ("keyword.operator", SYNTAX_FOREGROUND, false),
    ("storage", 0xB4_8E_AD, false),
    ("support.macro", 0x8F_A1_B3, false),
    ("entity.name.function", 0x8F_A1_B3, false),
    ("support.function", 0x8F_A1_B3, false),
    ("variable.function", 0x8F_A1_B3, false),
    ("entity.name.tag", 0x8F_A1_B3, false),
    ("entity.name.type", 0x96_B5_B4, false),
    ("entity.name.class", 0x96_B5_B4, false),
    ("entity.name.struct", 0x96_B5_B4, false),
    ("entity.name.enum", 0x96_B5_B4, false),
    ("entity.name.trait", 0x96_B5_B4, false),
    ("support.type", 0x96_B5_B4, false),
    ("support.class", 0x96_B5_B4, false),
    ("entity.other.attribute-name", 0xD0_87_70, false),
    ("variable.parameter", 0xD8_DE_E9, false),
    ("invalid", 0xBF_61_6A, false),
];

fn syn_color(hex: u32) -> SynColor {
    SynColor {
        r: (hex >> 16) as u8,
        g: (hex >> 8) as u8,
        b: (hex & 0xFF) as u8,
        a: 0xFF,
    }
}

/// 自建高亮主题（见 SYNTAX_PALETTE 的说明），进程内只建一次
fn syntax_theme() -> &'static SyntectTheme {
    SYNTAX_THEME.get_or_init(|| {
        let scopes = SYNTAX_PALETTE
            .iter()
            .map(|(selector, hex, italic)| ThemeItem {
                scope: selector
                    .parse::<ScopeSelectors>()
                    .expect("内置 scope 选择器是源码里的字面量，写错即编译期可知"),
                style: StyleModifier {
                    foreground: Some(syn_color(*hex)),
                    background: None,
                    font_style: italic.then_some(FontStyle::ITALIC),
                },
            })
            .collect();
        SyntectTheme {
            name: Some("wem".to_string()),
            author: None,
            settings: ThemeSettings {
                foreground: Some(syn_color(SYNTAX_FOREGROUND)),
                background: None,
                ..Default::default()
            },
            scopes,
        }
    })
}

fn to_ratatui_style(s: syntect::highlighting::Style) -> Style {
    Style::default().fg(ratatui::style::Color::Rgb(
        s.foreground.r,
        s.foreground.g,
        s.foreground.b,
    ))
}

fn highlight_code(code: &str, lang: &str) -> Vec<Vec<Span<'static>>> {
    if code.len() > HL_MAX_BYTES
        || code.lines().count() > HL_MAX_LINES
        || code.lines().any(|l| l.len() > HL_MAX_LINE_LEN)
    {
        return code
            .lines()
            .map(|l| vec![Span::raw(l.to_string())])
            .collect();
    }
    let ps = syntax_set();
    let syntax = ps
        .find_syntax_by_token(lang)
        .or_else(|| ps.find_syntax_by_name(lang))
        .unwrap_or_else(|| ps.find_syntax_plain_text());
    let mut h = HighlightLines::new(syntax, syntax_theme());
    let mut lines: Vec<Vec<Span<'static>>> = Vec::new();
    for line in code.lines() {
        let regions = h.highlight_line(line, ps).unwrap_or_default();
        lines.push(
            regions
                .into_iter()
                .map(|(s, t)| Span::styled(t.to_string(), to_ratatui_style(s)))
                .collect(),
        );
    }
    if lines.is_empty() {
        lines.push(Vec::new());
    }
    lines
}

/// 增量行高亮器：流式期围栏代码块逐行追加时，只对**新增的每一行**高亮一次，
/// 行状态（ParseState + HighlightState）在 HighlightLines 内跨行延续。
///
/// 为什么必须有它：完成态走 highlight_code（一次性整块），但流式期开着的
/// 围栏每帧都在长——若整块重高亮就是 O(围栏长度)/帧，整个流式期 O(n²)
/// （实测 64KB 围栏平均 277ms/帧、最坏 821ms）。延续状态后每次追加只算新行。
///
/// 护栏与 highlight_code 同源（同一组常量）：越限即退化为纯文本并置
/// disabled，此后不再尝试——一个超大围栏不会把帧拖死。
pub struct IncrementalHighlighter {
    hl: HighlightLines<'static>,
    ps: &'static SyntaxSet,
    disabled: bool,
    bytes: usize,
    lines: usize,
}

impl IncrementalHighlighter {
    pub fn new(lang: &str) -> Self {
        let ps = syntax_set();
        let syntax = ps
            .find_syntax_by_token(lang)
            .or_else(|| ps.find_syntax_by_name(lang))
            .unwrap_or_else(|| ps.find_syntax_plain_text());
        Self {
            hl: HighlightLines::new(syntax, syntax_theme()),
            ps,
            disabled: false,
            bytes: 0,
            lines: 0,
        }
    }

    /// 高亮一行（不含换行符），返回该行的 spans。越限后退化为裸文本
    pub fn line(&mut self, line: &str) -> Vec<Span<'static>> {
        self.bytes += line.len();
        self.lines += 1;
        if self.disabled
            || self.bytes > HL_MAX_BYTES
            || self.lines > HL_MAX_LINES
            || line.len() > HL_MAX_LINE_LEN
        {
            self.disabled = true;
            return vec![Span::raw(line.to_string())];
        }
        let regions = self.hl.highlight_line(line, self.ps).unwrap_or_default();
        regions
            .into_iter()
            .map(|(s, t)| Span::styled(t.to_string(), to_ratatui_style(s)))
            .collect()
    }
}

// ─── 块级 AST（宽度无关）──────────────────────────────────────

#[derive(Debug, Clone)]
pub enum MdBlock {
    Heading {
        #[allow(dead_code)]
        level: u8,
        spans: Vec<Span<'static>>,
    },
    /// H1 下方细线（宽度由 render 决定）
    HeadingRule,
    /// 强制换行（markdown 行尾 \\ 或两个空格）
    HardBreak,
    /// 普通段落（含行内样式）
    Paragraph { spans: Vec<Span<'static>> },
    /// 空行
    Blank,
    /// 围栏代码块（已 syntect 高亮，每行一组 spans）
    CodeBlock {
        lang: String,
        lines: Vec<Vec<Span<'static>>>,
    },
    /// 表格
    Table {
        aligns: Vec<Alignment>,
        rows: Vec<Vec<String>>,
    },
    /// 列表项，spans[0] 是 bullet（含缩进+bullet符号），后续是正文
    ListItem {
        #[allow(dead_code)]
        depth: usize,
        spans: Vec<Span<'static>>,
    },
    /// 引用块
    BlockQuote { spans: Vec<Span<'static>> },
}

/// 解析结果（块序列）。句柄被 app 的 ChatEntry 缓存——一条助手消息一份，
/// 首次渲染解析、之后只重排版。app 持有渲染缓存类型是有意的安排
///（缓存与它的失效规则要同处），见 lib.rs 的分层说明
#[derive(Debug, Clone)]
pub struct ParsedMarkdown {
    blocks: Vec<MdBlock>,
}

// ─── Parse ─────────────────────────────────────────────────────

pub fn parse(text: &str) -> ParsedMarkdown {
    let mut blocks: Vec<MdBlock> = Vec::new();
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut style_stack: Vec<Style> = vec![Style::default()];
    let mut list_depth: usize = 0;
    let mut heading_level: Option<u8> = None;

    let mut in_codeblock = false;
    let mut code_lang = String::new();
    let mut code_buf = String::new();

    let mut in_table = false;
    let mut table_aligns: Vec<Alignment> = Vec::new();
    let mut table_rows: Vec<Vec<String>> = Vec::new();
    let mut cur_row: Vec<String> = Vec::new();
    let mut cur_cell = String::new();

    let opts = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    let parser = Parser::new_ext(text, opts);

    for event in parser {
        // ── 代码块内 ──
        if in_codeblock {
            match event {
                Event::Text(t) => code_buf.push_str(&t),
                Event::End(TagEnd::CodeBlock) => {
                    let highlighted = highlight_code(code_buf.trim_end_matches('\n'), &code_lang);
                    blocks.push(MdBlock::CodeBlock {
                        lang: std::mem::take(&mut code_lang),
                        lines: highlighted,
                    });
                    in_codeblock = false;
                    code_buf.clear();
                }
                _ => {}
            }
            continue;
        }

        // ── 表格内 ──
        if in_table {
            match event {
                Event::Start(Tag::TableCell) => cur_cell.clear(),
                Event::End(TagEnd::TableCell) => cur_row.push(std::mem::take(&mut cur_cell)),
                Event::Start(Tag::TableRow | Tag::TableHead) => cur_row.clear(),
                Event::End(TagEnd::TableRow | TagEnd::TableHead) => {
                    table_rows.push(std::mem::take(&mut cur_row))
                }
                Event::Text(t) => cur_cell.push_str(&t),
                Event::Code(c) => cur_cell.push_str(&c),
                Event::End(TagEnd::Table) => {
                    blocks.push(MdBlock::Table {
                        aligns: std::mem::take(&mut table_aligns),
                        rows: std::mem::take(&mut table_rows),
                    });
                    in_table = false;
                }
                _ => {}
            }
            continue;
        }

        match event {
            // ── Start tags ──
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => {
                    if !spans.is_empty() {
                        blocks.push(MdBlock::Paragraph {
                            spans: std::mem::take(&mut spans),
                        });
                    }
                    heading_level = Some(match level {
                        pulldown_cmark::HeadingLevel::H1 => 1,
                        pulldown_cmark::HeadingLevel::H2 => 2,
                        pulldown_cmark::HeadingLevel::H3 => 3,
                        pulldown_cmark::HeadingLevel::H4 => 4,
                        pulldown_cmark::HeadingLevel::H5 => 5,
                        pulldown_cmark::HeadingLevel::H6 => 6,
                    });
                    style_stack.push(
                        Style::default()
                            .add_modifier(Modifier::BOLD)
                            .fg(theme::accent()),
                    );
                }
                Tag::Strong => style_stack.push(
                    style_stack
                        .last()
                        .copied()
                        .unwrap_or_default()
                        .add_modifier(Modifier::BOLD),
                ),
                Tag::Emphasis => style_stack.push(
                    style_stack
                        .last()
                        .copied()
                        .unwrap_or_default()
                        .add_modifier(Modifier::ITALIC),
                ),
                Tag::Strikethrough => style_stack.push(
                    style_stack
                        .last()
                        .copied()
                        .unwrap_or_default()
                        .add_modifier(Modifier::CROSSED_OUT),
                ),
                Tag::CodeBlock(kind) => {
                    if !spans.is_empty() {
                        blocks.push(MdBlock::Paragraph {
                            spans: std::mem::take(&mut spans),
                        });
                    }
                    in_codeblock = true;
                    code_lang = match kind {
                        CodeBlockKind::Fenced(l) => l.into_string(),
                        CodeBlockKind::Indented => String::new(),
                    };
                }
                Tag::BlockQuote(_) => {
                    if !spans.is_empty() {
                        blocks.push(MdBlock::Paragraph {
                            spans: std::mem::take(&mut spans),
                        });
                    }
                    style_stack.push(Style::default().fg(theme::subtle()));
                }
                Tag::List(_) => list_depth += 1,
                Tag::Item => {
                    // 不 flush spans！旧代码在这里只 push bullet，用当前 spans 继续收集
                    let indent = " ".repeat((list_depth.saturating_sub(1)) * 2);
                    let bullet = if list_depth == 1 { "•" } else { "—" };
                    spans.push(Span::styled(
                        format!("{}{} ", indent, bullet),
                        Style::default().fg(theme::accent()),
                    ));
                }
                Tag::Link { .. } => style_stack.push(
                    Style::default()
                        .fg(theme::accent())
                        .add_modifier(Modifier::UNDERLINED),
                ),
                Tag::Table(aligns) => {
                    if !spans.is_empty() {
                        blocks.push(MdBlock::Paragraph {
                            spans: std::mem::take(&mut spans),
                        });
                    }
                    in_table = true;
                    table_aligns = aligns.to_vec();
                }
                _ => {}
            },

            // ── End tags ──
            Event::End(tag) => match tag {
                TagEnd::Heading(_) => {
                    let level = heading_level.take().unwrap_or(1);
                    blocks.push(MdBlock::Heading {
                        level,
                        spans: std::mem::take(&mut spans),
                    });
                    if level == 1 {
                        blocks.push(MdBlock::HeadingRule);
                    }
                    style_stack.pop();
                }
                TagEnd::Paragraph => {
                    if !spans.is_empty() {
                        blocks.push(MdBlock::Paragraph {
                            spans: std::mem::take(&mut spans),
                        });
                        blocks.push(MdBlock::Blank);
                    }
                    style_stack.truncate(1);
                }
                TagEnd::Strong | TagEnd::Emphasis | TagEnd::Strikethrough => {
                    style_stack.pop();
                }
                TagEnd::BlockQuote => {
                    if !spans.is_empty() {
                        blocks.push(MdBlock::BlockQuote {
                            spans: std::mem::take(&mut spans),
                        });
                        blocks.push(MdBlock::Blank);
                    }
                    style_stack.pop();
                }
                TagEnd::Link => {
                    style_stack.pop();
                }
                TagEnd::Item => {
                    // spans 包含 [bullet_span, ...content_spans]
                    if !spans.is_empty() {
                        blocks.push(MdBlock::ListItem {
                            depth: list_depth,
                            spans: std::mem::take(&mut spans),
                        });
                    }
                }
                TagEnd::List(_) => list_depth = list_depth.saturating_sub(1),
                _ => {}
            },

            // ── Text / Code / Break ──
            Event::Text(t) => {
                let s = style_stack.last().copied().unwrap_or_default();
                for (i, part) in t.split('\n').enumerate() {
                    if i > 0 {
                        blocks.push(MdBlock::HardBreak);
                    }
                    if !part.is_empty() {
                        spans.push(Span::styled(part.to_string(), s));
                    }
                }
            }
            Event::Code(c) => spans.push(Span::styled(
                c.into_string(),
                Style::default().fg(theme::accent()).bg(theme::code_bg()),
            )),
            Event::SoftBreak => spans.push(Span::raw(" ")),
            Event::HardBreak => {
                if !spans.is_empty() {
                    blocks.push(MdBlock::Paragraph {
                        spans: std::mem::take(&mut spans),
                    });
                }
                blocks.push(MdBlock::HardBreak);
            }
            _ => {}
        }
    }

    // 尾部残留
    if !spans.is_empty() {
        blocks.push(MdBlock::Paragraph {
            spans: std::mem::take(&mut spans),
        });
    }

    ParsedMarkdown { blocks }
}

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
            MdBlock::Heading { level: _, spans } => {
                lines.push(Line::from(spans.clone()));
            }
            MdBlock::HeadingRule => {
                lines.push(Line::from(Span::styled(
                    "─".repeat(w.min(40)),
                    Style::default().fg(theme::border()),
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
            MdBlock::ListItem { depth: _, spans } => {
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
    let bar_w = content_w.saturating_sub(label.width());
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

fn render_code_block(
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

// ─── 表格渲染 ──────────────────────────────────────────────────

fn render_table(rows: &[Vec<String>], aligns: &[Alignment], width: usize) -> Vec<Line<'static>> {
    if rows.is_empty() {
        return vec![];
    }
    let cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    if cols == 0 {
        return vec![];
    }

    // 每列最大宽度上限：均分可用宽度，min 8（对标 CodeWhale table_col_width）
    let max_col_w = (width.saturating_sub((cols + 1) * 3) / cols).max(8);

    // 每列实际宽度 = min(内容最宽, max_col_w) —— 自适应但不撑爆
    let mut widths = vec![0usize; cols];
    for (ci, w) in widths.iter_mut().enumerate().take(cols) {
        for row in rows {
            if let Some(cell) = row.get(ci) {
                *w = (*w).max(unicode_width::UnicodeWidthStr::width(cell.as_str()));
            }
        }
        *w = (*w).min(max_col_w);
    }

    let border = Style::default().fg(theme::border());
    let cell_style = Style::default().fg(theme::text());
    let head_style = Style::default()
        .fg(theme::accent())
        .add_modifier(Modifier::BOLD);

    // 水平边框行：left + (─×w+2 + mid)* + right
    let build_border_line =
        |left: &'static str, mid: &'static str, right: &'static str| -> Line<'static> {
            let mut spans = vec![Span::styled(left, border)];
            for (ci, w) in widths.iter().enumerate().take(cols) {
                spans.push(Span::styled("─".repeat(*w + 2), border));
                if ci < cols - 1 {
                    spans.push(Span::styled(mid, border));
                }
            }
            spans.push(Span::styled(right, border));
            Line::from(spans)
        };

    let mut out = Vec::new();
    // 顶部 ┌─┬─┐
    out.push(build_border_line("┌", "┬", "┐"));

    let last = rows.len();
    for (ri, row) in rows.iter().enumerate() {
        let style = if ri == 0 { head_style } else { cell_style };

        // 每个单元格按列宽 word-wrap（对标 CodeWhale wrap_cell_text）
        // 超长内容折成多行，行高 = 最高列折行数
        let wrapped: Vec<Vec<String>> = (0..cols)
            .map(|ci| wrap_cell(row.get(ci).map(String::as_str).unwrap_or(""), widths[ci]))
            .collect();
        let row_height = wrapped.iter().map(Vec::len).max().unwrap_or(1).max(1);

        // 每个视觉行画 │ seg │ seg │，短单元格补空白保持列对齐
        for vh in 0..row_height {
            let mut spans = vec![Span::styled("│ ", border)];
            for (ci, w) in widths.iter().enumerate().take(cols) {
                let seg = wrapped[ci].get(vh).map(String::as_str).unwrap_or("");
                let cw = unicode_width::UnicodeWidthStr::width(seg);
                let pad = w.saturating_sub(cw);
                // 对齐仅对单行单元格生效；多行 wrap 时左对齐
                let (l, r) = if row_height == 1 {
                    let align = aligns.get(ci).copied().unwrap_or(Alignment::None);
                    match align {
                        Alignment::Center => (pad / 2, pad - pad / 2),
                        Alignment::Right => (pad, 0),
                        _ => (0, pad),
                    }
                } else {
                    (0, pad)
                };
                if l > 0 {
                    spans.push(Span::raw(" ".repeat(l)));
                }
                spans.push(Span::styled(seg.to_string(), style));
                if r > 0 {
                    spans.push(Span::raw(" ".repeat(r)));
                }
                spans.push(Span::styled(" │ ", border));
            }
            out.push(Line::from(spans));
        }

        // 只分隔表头与正文；正文各行靠列宽和空白分组，避免满屏横线。
        if ri == 0 && last > 1 {
            out.push(build_border_line("├", "┼", "┤"));
        }
    }

    // 底部 └─┴─┘
    out.push(build_border_line("└", "┴", "┘"));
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
        // 超长不可断片段（整段中文、长 URL、长 hash）：按字符硬折成多段，每段
        // 一行（续段带续行前缀）。不折的话整段落进一行，被上层按整屏宽兜底
        // 折行——续行丢掉正文缩进，而中文正文最常见的形态正是「一整段没空格」
        if ww > max_w && !word.trim().is_empty() {
            if !cur.is_empty() {
                out.push(Line::from(std::mem::take(&mut cur)));
                first_line = false;
            }
            let mut seg: Vec<Span<'static>> = Vec::new();
            let mut seg_w = 0usize;
            for ch in word.chars() {
                let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
                if seg_w + cw > max_w && seg_w > 0 {
                    out.push(Line::from(std::mem::take(&mut seg)));
                    first_line = false;
                    if !cont_prefix.is_empty() {
                        seg.push(Span::raw(cont_prefix.to_string()));
                        seg_w = cont_w;
                    } else {
                        seg_w = 0;
                    }
                }
                seg.push(Span::styled(ch.to_string(), *word_style));
                seg_w += cw;
            }
            // 尾段留在当前行，后续单词可继续续接
            cur = seg;
            cur_w = seg_w;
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

/// 这一行是不是 markdown 顶层块的起始（标题 / 列表项）——流式提交的边界
/// 判据之一。刻意不认引用（`>`）：连续引用行在 markdown 里是一个块，
/// 切在中间会把它拆成两个
fn starts_block(trimmed: &str) -> bool {
    if trimmed.starts_with('#') {
        return true;
    }
    let mut chars = trimmed.chars();
    match chars.next() {
        // 无序列表项：`- `、`* `、`+ `（`---` 这类分隔线不在此列）
        Some('-') | Some('*') | Some('+') => chars.next() == Some(' '),
        // 有序列表项：`1. `、`12) `
        Some(c) if c.is_ascii_digit() => {
            let digits = trimmed.chars().take_while(char::is_ascii_digit).count();
            matches!(trimmed[digits..].chars().next(), Some('.') | Some(')'))
                && trimmed[digits + 1..].starts_with(' ')
        }
        _ => false,
    }
}

/// 流式文本的稳定前缀长度：从哪里切断，前缀的块级结构不再随追加变化
///（可独立解析并缓存）。边界 = 不在围栏内的空行，或一个「新块起始行」的
/// 行首（标题 / 列表项 / 围栏开）；围栏闭合之后也是边界。
///
/// 只认空行会让列表与逐行内容没有边界，整段每帧重新 parse + render
///（实测 256KB 列表 19ms/帧，正是模块注释声称已消灭的那类 O(n²)）。
/// 连续普通行不切——它们本就是同一段落，切开会在段落中间插入结构。
///
/// from 是已知的安全起点（上次的边界）：边界按构造必在围栏外，从那里续扫
/// 不必重看前面的内容（每帧从 0 重扫会随文本长度线性变慢）
pub fn stable_prefix_len(text: &str, from: usize) -> usize {
    let mut from = from.min(text.len());
    // 起点落在字符中间（文本被改写）时退回最近的字符边界
    while from > 0 && !text.is_char_boundary(from) {
        from -= 1;
    }
    let mut fence_open = false;
    let mut boundary = from;
    let mut pos = from;
    for line in text[from..].split_inclusive('\n') {
        let trimmed = line.trim_start();
        let is_fence = trimmed.starts_with("```") || trimmed.starts_with("~~~");
        if is_fence {
            if fence_open {
                fence_open = false;
                boundary = pos + line.len(); // 围栏闭合之后安全
            } else {
                fence_open = true;
                boundary = pos; // 围栏开：之前的内容已完整
            }
        } else if !fence_open {
            if line.trim().is_empty() {
                boundary = pos + line.len();
            } else if starts_block(trimmed) {
                boundary = pos;
            }
        }
        pos += line.len();
    }
    boundary
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// 稳定前缀：空行、新块起始行（标题 / 列表项）、围栏闭合处都是边界；
    /// 围栏内的空行不算；续扫（from）只看向后的内容
    #[test]
    fn stable_prefix_scanner() {
        // 空行边界
        assert_eq!(stable_prefix_len("a\n\nb", 0), 3);
        // 无边界
        assert_eq!(stable_prefix_len("abc", 0), 0);
        // 围栏之前的空行是边界
        assert_eq!(stable_prefix_len("p1\n\n```\nx", 0), 4, "边界停在围栏之前");
        // 未闭合围栏：整段留作尾部（围栏内的空行不算边界）
        assert_eq!(
            stable_prefix_len("```\ncode\n\nmore", 0),
            0,
            "未闭合围栏整段是尾部"
        );
        // 围栏闭合之后整段都稳定
        let closed = "```\ncode\n\nmore\n```";
        assert_eq!(
            stable_prefix_len(closed, 0),
            closed.len(),
            "闭合围栏之后全部稳定"
        );
        // 列表项：每项之首是边界——无空行的列表也能推进稳定前缀
        //（只认空行时整串列表每帧重解析）
        assert_eq!(
            stable_prefix_len("- a\n- b\n- c\n", 0),
            8,
            "边界在最后一项之前"
        );
        // 标题同理
        assert_eq!(stable_prefix_len("正文\n## 小节\n", 0), 7);
        // 续扫：从上次的边界往后看，没有新边界就停在起点
        assert_eq!(stable_prefix_len("- a\n- b\n", 5), 5);
    }

    /// 高亮配色表要真的生效：scope 选择器写错一个字，那一类词就整块退回
    /// 默认色——屏幕上看起来是「高亮没了」，却不报错。顺带盯住换色这件事
    /// 本身：常量/数字不再用 base16 的芥末黄（黄压在深灰代码底上最刺眼）
    #[test]
    fn syntax_palette_colors_each_token_class_distinctly() {
        let lines = highlight_code("fn main() { let s = \"x\"; let n = 42; }", "rs");
        let colors: std::collections::HashSet<_> =
            lines[0].iter().filter_map(|s| s.style.fg).collect();
        assert!(
            colors.len() >= 4,
            "关键字 / 函数名 / 字符串 / 数字应各有其色: {colors:?}"
        );
        assert!(
            !colors.contains(&ratatui::style::Color::Rgb(235, 203, 139)),
            "不再使用 base16-ocean 的芥末黄: {colors:?}"
        );
    }

    #[test]
    fn inline_code_uses_accent_on_code_surface() {
        let parsed = parse("运行 `cargo check` 验证");
        let MdBlock::Paragraph { spans } = &parsed.blocks[0] else {
            panic!("expected paragraph");
        };
        let code = spans
            .iter()
            .find(|span| span.content.contains("cargo check"))
            .expect("inline code span");
        assert_eq!(code.style.fg, Some(theme::accent()));
        assert_eq!(code.style.bg, Some(theme::code_bg()));
    }

    #[test]
    fn table_keeps_only_the_header_separator() {
        let rows = vec![
            vec!["A".into(), "B".into()],
            vec!["1".into(), "2".into()],
            vec!["3".into(), "4".into()],
        ];
        let lines = render_table(&rows, &[], 80);
        let separators = lines
            .iter()
            .filter(|line| line.spans.iter().any(|span| span.content.contains('├')))
            .count();
        assert_eq!(separators, 1, "正文行之间不再画满屏横线");
    }
}
