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
        spans: Vec<Span<'static>>,
    },
    /// H1 下方细线（宽度由 render 决定）
    HeadingRule,
    /// 强制换行（markdown 行尾 \\ 或两个空格）
    HardBreak,
    /// 普通段落（含行内样式）
    Paragraph {
        spans: Vec<Span<'static>>,
    },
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
        spans: Vec<Span<'static>>,
    },
    /// 引用块
    BlockQuote {
        spans: Vec<Span<'static>>,
    },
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
    let label = super::text::truncate_width(&label, content_w + 1);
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

fn render_table(rows: &[Vec<String>], aligns: &[Alignment], width: usize) -> Vec<Line<'static>> {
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
