//! Markdown → ratatui Line 渲染
//!
//! pulldown-cmark 解析 + syntect 代码块语法高亮（对标 Claude Code）。
//! 支持：代码块（高亮 + 完整边框 + 语言标签）、表格（列对齐 + 表头分隔）、
//! 标题（H1 下细线）/粗体/斜体/列表（多级缩进）/引用/链接/行内代码/删除线。

use std::sync::OnceLock;

use ratatui::{
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, Options, Parser, Tag, TagEnd};
use syntect::easy::HighlightLines;
use syntect::highlighting::{Theme as SyntectTheme, ThemeSet};
use syntect::parsing::SyntaxSet;

use super::theme;

// ─── syntect 全局 ──────────────────────────────────────────────

static SYNTAX_SET: OnceLock<SyntaxSet> = OnceLock::new();
static SYNTAX_THEME: OnceLock<SyntectTheme> = OnceLock::new();

fn syntax_set() -> &'static SyntaxSet {
    SYNTAX_SET.get_or_init(SyntaxSet::load_defaults_newlines)
}

fn syntax_theme() -> &'static SyntectTheme {
    SYNTAX_THEME.get_or_init(|| {
        let t = ThemeSet::load_defaults();
        t.themes
            .get("base16-ocean.dark")
            .or_else(|| t.themes.values().next())
            .cloned()
            .unwrap_or_default()
    })
}

fn to_ratatui_style(s: syntect::highlighting::Style) -> Style {
    Style::default().fg(Color::Rgb(s.foreground.r, s.foreground.g, s.foreground.b))
}

fn highlight_codeblock(code: &str, lang: &str) -> Vec<Line<'static>> {
    let ps = syntax_set();
    let syntax = ps
        .find_syntax_by_token(lang)
        .or_else(|| ps.find_syntax_by_name(lang))
        .unwrap_or_else(|| ps.find_syntax_plain_text());
    let mut h = HighlightLines::new(syntax, syntax_theme());
    let border = Style::default().fg(theme::INACTIVE); // 边框用 INACTIVE（比 BORDER 亮，清晰）

    let mut out = Vec::new();
    for line in code.lines() {
        let regions = h.highlight_line(line, ps).unwrap_or_default();
        let mut spans: Vec<Span<'static>> = vec![Span::styled("│ ", border)];
        spans.extend(regions.into_iter().map(|(s, t)| Span::styled(t.to_string(), to_ratatui_style(s))));
        out.push(Line::from(spans));
    }
    out
}

// ─── 表格渲染 ──────────────────────────────────────────────────

fn render_table(rows: &[Vec<String>], aligns: &[Alignment]) -> Vec<Line<'static>> {
    if rows.is_empty() {
        return vec![];
    }
    let cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
    if cols == 0 {
        return vec![];
    }
    let mut widths = vec![0usize; cols];
    for row in rows {
        for (i, cell) in row.iter().enumerate().take(cols) {
            widths[i] = widths[i].max(unicode_width::UnicodeWidthStr::width(cell.as_str()));
        }
    }
    let border = Style::default().fg(theme::INACTIVE); // 边框用 INACTIVE（比 BORDER 亮，清晰）
    let cell_style = Style::default().fg(theme::TEXT);
    let mut out = Vec::new();

    for (ri, row) in rows.iter().enumerate() {
        let mut spans: Vec<Span<'static>> = vec![Span::styled("│ ", border)];
        for (i, cell) in row.iter().enumerate().take(cols) {
            let w = widths[i];
            let cw = unicode_width::UnicodeWidthStr::width(cell.as_str());
            let pad = w - cw;
            let align = aligns.get(i).copied().unwrap_or(Alignment::None);
            let (l, r) = match align {
                Alignment::Center => (pad / 2, pad - pad / 2),
                Alignment::Right => (pad, 0),
                _ => (0, pad),
            };
            if l > 0 { spans.push(Span::raw(" ".repeat(l))); }
            spans.push(Span::styled(cell.clone(), cell_style));
            if r > 0 { spans.push(Span::raw(" ".repeat(r))); }
            spans.push(Span::styled(" │ ", border));
        }
        out.push(Line::from(spans));
        if ri == 0 {
            let mut sep: Vec<Span<'static>> = vec![Span::styled("├", border)];
            for (i, w) in widths.iter().enumerate().take(cols) {
                sep.push(Span::styled("─".repeat(*w + 2), border));
                if i < cols - 1 {
                    sep.push(Span::styled("┼", border));
                }
            }
            sep.push(Span::styled("┤", border));
            out.push(Line::from(sep));
        }
    }
    out
}

// ─── 主渲染 ──────────────────────────────────────────────────

pub fn render_lines(text: &str) -> Vec<Line<'static>> {
    let mut lines: Vec<Line> = Vec::new();
    let mut spans: Vec<Span> = Vec::new();
    let mut current_style = Style::default();
    let mut list_depth: usize = 0; // 列表层级（嵌套缩进用）
    let mut heading_level: Option<u8> = None; // 标题层级（H1 下加细线）

    // 代码块模式
    let mut in_codeblock = false;
    let mut code_lang = String::new();
    let mut code_buf = String::new();

    // 表格模式
    let mut in_table = false;
    let mut table_aligns: Vec<Alignment> = Vec::new();
    let mut table_rows: Vec<Vec<String>> = Vec::new();
    let mut current_row: Vec<String> = Vec::new();
    let mut current_cell = String::new();

    let opts = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
    let parser = Parser::new_ext(text, opts);

    for event in parser {
        // 代码块内：只收集文本，CodeBlock End 时高亮
        if in_codeblock {
            match event {
                Event::Text(t) => code_buf.push_str(&t),
                Event::End(TagEnd::CodeBlock) => {
                    let border = Style::default().fg(theme::INACTIVE); // 边框用 INACTIVE（比 BORDER 亮，清晰）
                    // 顶部边框 + 语言标签
                    let label = if code_lang.is_empty() {
                        String::new()
                    } else {
                        format!(" {} ", code_lang)
                    };
                    lines.push(Line::from(vec![
                        Span::styled("┌─", border),
                        Span::styled(label, Style::default().fg(theme::SUBTLE).add_modifier(Modifier::ITALIC)),
                        Span::styled("┐", border),
                    ]));
                    lines.extend(highlight_codeblock(code_buf.trim_end_matches('\n'), &code_lang));
                    // 底部边框
                    lines.push(Line::from(Span::styled("└──────┘", border)));
                    in_codeblock = false;
                    code_lang.clear();
                    code_buf.clear();
                    current_style = Style::default();
                }
                _ => {}
            }
            continue;
        }

        // 表格内：收集单元格，Table End 时渲染
        if in_table {
            match event {
                Event::Start(Tag::TableCell) => { current_cell.clear(); }
                Event::End(TagEnd::TableCell) => { current_row.push(std::mem::take(&mut current_cell)); }
                Event::Start(Tag::TableRow | Tag::TableHead) => { current_row.clear(); }
                Event::End(TagEnd::TableRow | TagEnd::TableHead) => { table_rows.push(std::mem::take(&mut current_row)); }
                Event::Text(t) => { current_cell.push_str(&t); }
                Event::Code(c) => { current_cell.push_str(&c); }
                Event::End(TagEnd::Table) => {
                    lines.extend(render_table(&table_rows, &table_aligns));
                    in_table = false;
                    table_rows.clear();
                    table_aligns.clear();
                }
                _ => {}
            }
            continue;
        }

        match event {
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => {
                    heading_level = Some(match level {
                        pulldown_cmark::HeadingLevel::H1 => 1,
                        pulldown_cmark::HeadingLevel::H2 => 2,
                        pulldown_cmark::HeadingLevel::H3 => 3,
                        pulldown_cmark::HeadingLevel::H4 => 4,
                        pulldown_cmark::HeadingLevel::H5 => 5,
                        pulldown_cmark::HeadingLevel::H6 => 6,
                    });
                    current_style = Style::default()
                        .add_modifier(Modifier::BOLD)
                        .fg(match level {
                            pulldown_cmark::HeadingLevel::H1 | pulldown_cmark::HeadingLevel::H2 => theme::ACCENT,
                            _ => theme::TEXT,
                        });
                }
                Tag::Strong => { current_style = current_style.add_modifier(Modifier::BOLD); }
                Tag::Emphasis => { current_style = current_style.add_modifier(Modifier::ITALIC); }
                Tag::Strikethrough => { current_style = current_style.add_modifier(Modifier::CROSSED_OUT); }
                Tag::CodeBlock(kind) => {
                    in_codeblock = true;
                    code_lang = match kind {
                        CodeBlockKind::Fenced(lang) => lang.into_string(),
                        CodeBlockKind::Indented => String::new(),
                    };
                    if !spans.is_empty() { lines.push(Line::from(std::mem::take(&mut spans))); }
                }
                Tag::BlockQuote(_) => {
                    current_style = Style::default().fg(theme::SUBTLE);
                    spans.push(Span::styled("│ ", Style::default().fg(theme::SUBTLE)));
                }
                Tag::List(_) => { list_depth += 1; }
                Tag::Item => {
                    // 多级缩进：层级越深缩进越多，bullet 用 •/- 区分
                    let indent = " ".repeat((list_depth.saturating_sub(1)) * 2);
                    let bullet = if list_depth == 1 { "•" } else { "—" };
                    spans.push(Span::styled(format!("{}{} ", indent, bullet), Style::default().fg(theme::ACCENT)));
                }
                Tag::Link { .. } => { current_style = Style::default().fg(theme::ACCENT).add_modifier(Modifier::UNDERLINED); }
                Tag::Table(aligns) => {
                    in_table = true;
                    table_aligns = aligns.iter().copied().collect();
                    if !spans.is_empty() { lines.push(Line::from(std::mem::take(&mut spans))); }
                }
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Heading(_) => {
                    if !spans.is_empty() { lines.push(Line::from(std::mem::take(&mut spans))); }
                    // H1 下加细线，强化层级
                    if heading_level == Some(1) {
                        lines.push(Line::from(Span::styled("────────", Style::default().fg(theme::BORDER))));
                    }
                    heading_level = None;
                    current_style = Style::default();
                }
                TagEnd::Paragraph => {
                    if !spans.is_empty() {
                        lines.push(Line::from(std::mem::take(&mut spans)));
                        lines.push(Line::raw("")); // 段落间空行（可读性）
                    }
                    current_style = Style::default();
                }
                TagEnd::Strong => { current_style = current_style.remove_modifier(Modifier::BOLD); }
                TagEnd::Emphasis => { current_style = current_style.remove_modifier(Modifier::ITALIC); }
                TagEnd::Strikethrough => { current_style = current_style.remove_modifier(Modifier::CROSSED_OUT); }
                TagEnd::BlockQuote | TagEnd::Link => { current_style = Style::default(); }
                TagEnd::Item => { if !spans.is_empty() { lines.push(Line::from(std::mem::take(&mut spans))); } }
                TagEnd::List(_) => { list_depth = list_depth.saturating_sub(1); }
                _ => {}
            },
            Event::Text(t) => {
                if t.contains('\n') {
                    let parts: Vec<&str> = t.split('\n').collect();
                    for (i, part) in parts.iter().enumerate() {
                        if !part.is_empty() { spans.push(Span::styled(part.to_string(), current_style)); }
                        if i < parts.len() - 1 { lines.push(Line::from(std::mem::take(&mut spans))); }
                    }
                } else {
                    spans.push(Span::styled(t.into_string(), current_style));
                }
            }
            Event::Code(c) => { spans.push(Span::styled(c.into_string(), Style::default().fg(theme::WARNING))); }
            Event::SoftBreak | Event::HardBreak => { if !spans.is_empty() { lines.push(Line::from(std::mem::take(&mut spans))); } }
            _ => {}
        }
    }
    if !spans.is_empty() { lines.push(Line::from(spans)); }
    lines
}
