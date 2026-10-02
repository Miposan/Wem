//! 文档视图渲染（浏览态 + 全屏编辑态）
//!
//! - 浏览态（默认）：文档列表 + 提示区，纯键盘操作（Enter 打开 / n 新建 / d 删除）
//! - 编辑态（全屏）：Markdown 文本编辑器，真实终端光标跟随
//!
//! 无左栏文档树——文档树用目录导航（→/←/g）+ 列表选择表达。

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Borders, List, ListItem, Paragraph},
};

// 边框容器 Block 与领域模型 Block 重名 → ratatui 的用别名
use ratatui::widgets::Block as WidgetBlock;

use crate::app::App;
use crate::app::docs_state::DocsMode;
use crate::ui::theme;

pub fn render(f: &mut Frame, app: &mut App, area: Rect) {
    // 编辑态：内容区全屏编辑；浏览态：文档列表（新建标题时底部多 1 行标题输入）
    if app.docs.mode == DocsMode::Edit {
        render_editor(f, app, area);
    } else if app.docs.new_title_active {
        let [content_area, title_area] =
            Layout::vertical([Constraint::Fill(1), Constraint::Length(3)]).areas(area);
        render_content(f, app, content_area);
        render_title_input(f, app, title_area);
    } else {
        // 浏览态无输入焦点：清除上一帧编辑光标，避免残留终端光标悬浮
        app.cursor_pos = None;
        render_content(f, app, area);
    }
}

// ─── 浏览态：内容区（提示 / 文档列表）────────────────────

fn render_content(f: &mut Frame, app: &mut App, area: Rect) {
    // 提示（帮助 / 删除确认 / 已删除 / 错误）优先显示，覆盖列表
    if !app.docs.status.is_empty() {
        render_status(f, app, area);
    } else {
        render_doc_list(f, app, area);
    }
}

/// 当前目录的文档列表（可选中滚动，选择始终可见）
fn render_doc_list(f: &mut Frame, app: &mut App, area: Rect) {
    let docs = app.docs.children_docs();
    let mut items: Vec<ListItem> = Vec::new();
    for (i, d) in docs.iter().enumerate() {
        let selected = i == app.docs.selected;
        items.push(ListItem::new(Line::from(Span::styled(
            format!("▸ {}", d.title),
            if selected {
                Style::default()
                    .fg(theme::select_fg())
                    .bg(theme::select_bg())
                    .bold()
            } else {
                Style::default().fg(theme::text())
            },
        ))));
    }
    if items.is_empty() {
        items.push(ListItem::new(Line::from(Span::styled(
            "  （空目录）← 上级 · n 新建文档",
            theme::subtle(),
        ))));
    }
    // 列表滚动跟随选中项（选择不在视口内时调整偏移，写回状态）
    let visible = area.height.saturating_sub(2) as usize;
    let scroll = if app.docs.selected < app.docs.list_scroll {
        app.docs.selected
    } else if visible > 0 && app.docs.selected >= app.docs.list_scroll + visible {
        app.docs.selected.saturating_add(1).saturating_sub(visible)
    } else {
        app.docs.list_scroll
    };
    app.docs.list_scroll = scroll;
    // 标题显示当前路径 + 键提示，如 "/工作/子项目"
    let title = format!(
        " {}（← 上级 · ⏎ 打开 · n 新建 · ? 帮助）",
        app.docs.cwd_path()
    );
    render_scroll_list(f, items, scroll, &title, area);
}

/// 通用滚动列表：裁剪 items 到可见区（ratatui 0.30 List 无 offset，手动裁剪）
fn render_scroll_list(
    f: &mut Frame,
    mut items: Vec<ListItem>,
    scroll: usize,
    title: &str,
    area: Rect,
) {
    let scroll = scroll.min(items.len().saturating_sub(1));
    let visible = items.split_off(scroll);
    let list = List::new(visible)
        .block(
            WidgetBlock::default()
                .borders(Borders::ALL)
                .border_style(theme::border())
                .title(title)
                .title_style(theme::inactive()),
        )
        .highlight_symbol("");
    f.render_widget(list, area);
}

/// 新建标题输入行（底部 1 行，仅 n 触发时显示）：输入超宽时水平滚动聚焦
fn render_title_input(f: &mut Frame, app: &mut App, area: Rect) {
    const PREFIX: &str = "标题：";
    let prompt = format!("{PREFIX}{}", app.docs.new_title);
    // 输入内容的显示宽度（前缀 + 全部输入；光标在末尾）
    let text_w = unicode_width::UnicodeWidthStr::width(PREFIX)
        + unicode_width::UnicodeWidthStr::width(app.docs.new_title.as_str());
    // 方框内可用宽度（去左右边框）
    let avail = area.width.saturating_sub(2) as usize;
    // 水平偏移：输入超出右边界时左移，让光标始终可见
    let h_scroll = text_w.saturating_sub(avail);

    let widget = Paragraph::new(Line::from(Span::styled(prompt, theme::accent())))
        .block(
            WidgetBlock::default()
                .borders(Borders::ALL)
                .border_style(theme::border()),
        )
        .scroll((0, h_scroll as u16));
    f.render_widget(widget, area);

    // 标题输入行真实光标：x = 边框 + 光标可见位置，y = 边框内第一行
    let cursor_x = area.x + 1 + (text_w.saturating_sub(h_scroll)) as u16;
    app.cursor_pos = Some((cursor_x, area.y + 1));
}

/// 命令结果（/help、错误、用法提示）显示在上半部分，可滚动
fn render_status(f: &mut Frame, app: &mut App, area: Rect) {
    let lines: Vec<Line<'static>> = app
        .docs
        .status
        .lines()
        .map(|l| Line::from(Span::styled(l.to_string(), theme::text())))
        .collect();
    let widget = Paragraph::new(lines)
        .block(
            WidgetBlock::default()
                .borders(Borders::ALL)
                .border_style(theme::border())
                .title(" 命令结果 ")
                .title_style(theme::inactive()),
        )
        .scroll((app.docs.status_scroll as u16, 0));
    f.render_widget(widget, area);
}

// ─── 编辑态：全屏块编辑器（真实光标）────────────────────────

/// 编辑态边框标题：文档名 + 保存键位；有 status 时追加在标题尾。
/// 编辑页此前完全不画 status——「保存失败」「含富块会降级」两种提示设了没人看：
/// 保存失败按 Esc 后画面毫无动静，用户以为存上了（内容其实没写）
fn edit_title(title: &str, status: &str) -> Line<'static> {
    let mut spans = vec![Span::styled(
        format!(" 编辑：{title}（Esc 保存）"),
        theme::inactive(),
    )];
    if !status.is_empty() {
        spans.push(Span::styled(
            format!("· {status} "),
            Style::default().fg(theme::warning()),
        ));
    }
    Line::from(spans)
}

fn render_editor(f: &mut Frame, app: &mut App, area: Rect) {
    let Some(open_id) = app.docs.open_doc.clone() else {
        let hint = Paragraph::new(Line::from(Span::styled(
            "（无打开文档）Esc 回命令态，/ls 打开文档",
            theme::subtle(),
        )))
        .block(
            WidgetBlock::default()
                .borders(Borders::ALL)
                .border_style(theme::border()),
        );
        f.render_widget(hint, area);
        return;
    };

    let title = app
        .docs
        .docs
        .iter()
        .find(|d| d.doc_id == open_id)
        .map(|d| d.title.clone())
        .unwrap_or_else(|| open_id.clone());

    // 默认无光标（清除上一帧位置）
    app.cursor_pos = None;
    // 写入可视行数（边框上下各占 1 行），供光标移动时滚动保持可见
    app.docs.edit_view_h = area.height.saturating_sub(2) as usize;

    // 标题行 + 空行（列表前两项；滚动后可能滚出视口）
    let title_item = ListItem::new(Line::from(Span::styled(
        format!("▸ {title}"),
        Style::default().fg(theme::accent()).bold(),
    )));
    let blank_item = ListItem::new(Line::from(""));

    // 编辑态：整篇文档是 Markdown 文本缓冲，按行渲染。
    // 性能：只构建可见行（虚拟化）——块序号预计算为纯整数数组（O(n) 无分配），
    // format/skip_width 只对可见行执行，避免大文档每帧整篇 clone + format。
    let edit_text = app.docs.edit_text.as_str();
    let total_lines = edit_text.lines().count();

    if total_lines == 0 {
        let mut items = vec![title_item, blank_item];
        items.push(ListItem::new(Line::from(Span::styled(
            "（空文档，直接输入内容）",
            theme::subtle(),
        ))));
        let list = List::new(items)
            .block(
                WidgetBlock::default()
                    .borders(Borders::ALL)
                    .border_style(theme::accent())
                    .title(edit_title(&title, &app.docs.status)),
            )
            .highlight_symbol("");
        f.render_widget(list, area);
        // 空文档也给可见光标（边框下第 3 行、序号 gutter 之后）——此前该
        // 分支提前 return 不设光标，新建文档要敲第一个字符才出现
        app.cursor_pos = Some((area.x + 4, area.y + 3));
        return;
    }

    // 行号列宽（按总行数位数，至少 2 位），帮助定位第几个块
    let num_width = total_lines.to_string().len().max(2);
    let gutter = num_width + 2; // "  1│ " → 序号 + │ + 空格

    // 水平滚动聚焦：光标行内容超宽时左移，让光标始终可见
    let cursor_line = edit_text.lines().nth(app.docs.edit_line).unwrap_or("");
    let before = cursor_line
        .chars()
        .take(app.docs.edit_col)
        .collect::<String>();
    let before_w = unicode_width::UnicodeWidthStr::width(before.as_str());
    let content_avail = area.width.saturating_sub(2).saturating_sub(gutter as u16) as usize;
    let h_scroll = before_w.saturating_sub(content_avail);

    // 每行的块序号/代码标记：缓存命中（编辑版本与长度未变）直接复用——
    // 未编辑帧零重扫（此前每帧 O(n) 重建两个 Vec，虚拟化只省了 format）
    let need_rebuild = match &app.docs.edit_render_cache {
        Some((v, len, nums, _)) => {
            *v != app.docs.edit_version || *len != edit_text.len() || nums.len() != total_lines
        }
        None => true,
    };
    if need_rebuild {
        let mut nums = vec![0u32; total_lines];
        let mut code = vec![false; total_lines];
        let mut block_num = 0u32;
        let mut in_code = false;
        for (i, l) in edit_text.lines().enumerate() {
            if l.trim_start().starts_with("```") {
                code[i] = true;
                if in_code {
                    in_code = false; // 闭合行
                } else {
                    in_code = true;
                    block_num += 1;
                    nums[i] = block_num;
                }
            } else if in_code {
                code[i] = true; // 代码块内部行
            } else {
                block_num += 1;
                nums[i] = block_num;
            }
        }
        app.docs.edit_render_cache = Some((app.docs.edit_version, edit_text.len(), nums, code));
    }
    let (line_nums, code_rows) = {
        // 上方 ensure 必已填充
        let (_, _, n, c) = app
            .docs
            .edit_render_cache
            .as_ref()
            .expect("编辑缓存必经上方 ensure 建立");
        (n, c)
    };

    // 虚拟化范围：items = [title, blank, ...内容行]，block_scroll 是 items 偏移。
    // 可见 items 区间 [vis_start, vis_end)，内容行区间 = items index - 2。
    let visible_rows = area.height.saturating_sub(2) as usize;
    let items_len = 2 + total_lines;
    let scroll = app.docs.block_scroll.min(items_len.saturating_sub(1));
    let vis_start = scroll;
    let vis_end = (scroll + visible_rows).min(items_len);
    let line_start = vis_start.saturating_sub(2);
    let line_end = vis_end.saturating_sub(2).min(total_lines);

    // 行样式缓存（避免每行重建 Style）
    let style_code_open = Style::default()
        .fg(theme::warning())
        .bg(theme::code_bg())
        .bold();
    let style_code_in = Style::default().fg(theme::text()).bg(theme::code_bg());
    let style_normal = Style::default().fg(theme::text());

    let mut items: Vec<ListItem> = Vec::with_capacity(vis_end - vis_start + 1);
    // 头部两行按 item 模型逐项补位：vis_start==1 时只滚掉标题、空行仍在——
    // 此前整体跳过两个头部 item 但算术只上移 scroll 个，滚动一格即错位一行
    if vis_start == 0 {
        items.push(title_item);
    }
    if vis_start <= 1 {
        items.push(blank_item);
    }
    for (i, l) in edit_text
        .lines()
        .enumerate()
        .skip(line_start)
        .take(line_end.saturating_sub(line_start))
    {
        let num = line_nums[i];
        let gutter_text = if num > 0 {
            format!("{:>width$}│ ", num, width = num_width)
        } else {
            format!("{:>width$}· ", "", width = num_width)
        };
        let style = if code_rows[i] {
            if l.trim_start().starts_with("```") {
                style_code_open
            } else {
                style_code_in
            }
        } else {
            style_normal
        };
        // 内容按 h_scroll 裁剪显示宽度（行号固定，光标聚焦处可见）
        let shown = skip_width(l, h_scroll);
        items.push(ListItem::new(Line::from(vec![
            Span::styled(gutter_text, theme::subtle()),
            Span::styled(shown, style),
        ])));
    }

    // 光标坐标：行号列宽 + 内容列宽（减去水平滚动偏移）；行受垂直滚动影响
    // （滚轮平移视口时光标夹到可视边缘，方向键移动时由 clamp_scroll_to_cursor 重新锚定回视口）
    let content_top = area.y + 3;
    let cursor_y =
        content_top as isize + app.docs.edit_line as isize - app.docs.block_scroll as isize;
    let y_min = area.y as isize + 1; // 内容首行（边框下方）
    let y_max = (area.y + area.height).saturating_sub(2) as isize; // 内容末行（边框上方）
    let y = cursor_y.clamp(y_min, y_max) as u16;
    let x = area.x + 1 + gutter as u16 + (before_w.saturating_sub(h_scroll)) as u16;
    app.cursor_pos = Some((x, y));

    let list = List::new(items)
        .block(
            WidgetBlock::default()
                .borders(Borders::ALL)
                .border_style(theme::accent())
                .title(edit_title(&title, &app.docs.status)),
        )
        .highlight_symbol("");
    f.render_widget(list, area);
}

/// 水平滚动裁剪：从字符串开头跳过 n 列显示宽度，返回剩余部分。
/// 光标行聚焦处必然有内容（h_scroll = 光标列 - 可视宽），其余行短于偏移则返回空。
/// 中文字符按显示宽度 2 计（与 unicode_width 一致）。
fn skip_width(s: &str, n: usize) -> String {
    if n == 0 {
        return s.to_string();
    }
    let mut w = 0usize;
    for (i, c) in s.char_indices() {
        w += unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if w > n {
            return s[i..].to_string();
        }
    }
    String::new()
}

// ─── 单元测试：命令输入行渲染 ─────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skip_width_skips_display_columns() {
        assert_eq!(skip_width("abcdef", 3), "def");
        assert_eq!(skip_width("ab", 3), "");
        // 中文按显示宽度 2 计：跳过 你（2 列）后从"好"开始
        assert_eq!(skip_width("你好world", 2), "好world");
        // 跳过 5 列 = 你(2)+好(2)+w(1)，从 o 开始
        assert_eq!(skip_width("你好world", 5), "orld");
    }
}
