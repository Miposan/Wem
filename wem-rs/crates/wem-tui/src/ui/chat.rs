//! 聊天区渲染 —— 对话条目、流式文本、工具卡片
//!
//! 渲染流程（方向 2/3 合并方案）：
//! 1. build_logical_lines 把 entries/streaming 转成带样式的逻辑行（保留各 entry 样式逻辑）
//! 2. layout::wrap_lines 按终端宽度 wrap 成视觉行 —— 解决 Paragraph::wrap 拿不到真实行数的问题
//! 3. 按 scroll 取 [scroll, scroll+visible) 虚拟窗口渲染（长对话只绘制可见行）
//! 4. 边缘 ▲/▼ 指示上方/下方仍有未显示内容；滚动脱离最新内容时，
//!    底部浮动 Jump to bottom 按钮 + 顶部吸附最近用户消息（对标 Claude Code）
//!
//! 配色统一走 theme（对标 Claude Code 语义化真彩色）。

use std::sync::Arc;

use ratatui::{
    Frame,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Padding, Paragraph},
};
use ratatui::layout::Rect;
use unicode_width::UnicodeWidthStr;

use crate::app::{App, ChatEntry, ToolCallStatus};
use crate::app::chat::{LayoutCache, LayoutKey, is_edit_tool};
use super::{layout, markdown, theme};

pub fn render_in_area(f: &mut Frame, app: &mut App, chat_area: Rect) {
    // 空对话的欢迎卡（新会话首屏引导；不进消息流，第一条消息发出即消失。
    // 恢复的会话有历史消息，不走这里）
    if app.chat.entries.is_empty()
        && app.chat.streaming_text.is_empty()
        && app.chat.streaming_thinking.is_empty()
    {
        render_welcome(f, app, chat_area);
        return;
    }
    app.scroll.chat_area = chat_area;
    let width = chat_area.width.max(1) as usize;
    let visible = chat_area.height.max(1) as usize;

    // ── ① entries 部分：布局缓存 ──
    // 键含 version（任何写入都 bump）/宽度/主题；有卡执行中时再含 tick——
    // spinner 帧在变，等于放弃缓存（执行中内容本来每帧在变，与无缓存时一致）。
    // 滚动、空闲、纯打字时键恒定：零 build 零 wrap。这是长对话下输入延迟
    // 和滚动卡顿的结构性根治——原来每次按键/滚动都全量重建几千行
    let has_running = app.chat.entries.iter().any(|e| {
        matches!(e, ChatEntry::ToolCard { status: ToolCallStatus::Running, .. })
    });
    let key = LayoutKey {
        version: app.chat.version,
        width,
        theme: theme::current_name(),
        has_running,
        tick: if has_running { app.tick_frame } else { 0 },
    };
    if app.chat.layout.key.as_ref() != Some(&key) {
        let built = build_entries_lines(app, width);
        let (visual, offsets) = layout::wrap_lines_with_offsets(&built.lines, width);
        app.chat.layout = LayoutCache {
            key: Some(key),
            visual,
            offsets,
            thinking_targets: built.thinking_targets,
            tool_targets: built.tool_targets,
            user_targets: built.user_targets,
        };
    }

    // ── ② streaming 部分：每帧增量（块小；空闲时为空 = 零成本）──
    let stream_lines = build_streaming_lines(app, width);
    let (s_visual, _) = layout::wrap_lines_with_offsets(&stream_lines, width);
    let entries_visual_len = app.chat.layout.visual.len();
    let total = entries_visual_len + s_visual.len();

    // ③ 滚动偏移：auto_scroll 贴底；手动滚动 clamp 到 [0, max_scroll]
    let max_scroll = total.saturating_sub(visible);
    // 到底恢复跟随（对标 Claude Code：滚回底部即重新粘最新）
    if !app.scroll.auto_follow && max_scroll > 0 && app.scroll.offset >= max_scroll {
        app.scroll.auto_follow = true;
    }
    let scroll = if app.scroll.auto_follow {
        max_scroll
    } else {
        app.scroll.offset.min(max_scroll)
    };
    app.scroll.offset = scroll; // 同步 clamp，避免越界

    // 记录本帧 thinking 折叠行在终端的位置（供鼠标点击命中）。仅记录可见行。
    // visual_row 来自缓存 offsets，是内容绝对视觉行索引（0 = 内容顶部）；
    // 可见窗口为 [scroll, scroll+visible)，映射到终端行 chat_area.y + (visual_row − scroll)。
    let cache = &app.chat.layout;
    app.chat.thinking_click_rows.clear();
    for (logical_idx, entry_idx) in &cache.thinking_targets {
        if let Some(&visual_row) = cache.offsets.get(*logical_idx)
            && visual_row >= scroll && visual_row < scroll + visible {
                let term_row = chat_area.y + (visual_row - scroll) as u16;
                app.chat.thinking_click_rows.push((term_row, *entry_idx));
            }
    }
    // 工具调用折叠行同理（标题行可点击 toggle）
    app.chat.tool_click_rows.clear();
    for (logical_idx, entry_idx) in &cache.tool_targets {
        if let Some(&visual_row) = cache.offsets.get(*logical_idx)
            && visual_row >= scroll && visual_row < scroll + visible {
                let term_row = chat_area.y + (visual_row - scroll) as u16;
                app.chat.tool_click_rows.push((term_row, *entry_idx));
            }
    }

    // 虚拟窗口：entries 段和 streaming 段各取可见部分（只 clone 可见的几十行）
    let e_skip = scroll.min(entries_visual_len);
    let e_take = visible.min(entries_visual_len.saturating_sub(scroll));
    let mut shown: Vec<Line> = cache.visual.iter().skip(e_skip).take(e_take).cloned().collect();
    shown.extend(
        s_visual.iter().skip(scroll.saturating_sub(entries_visual_len)).take(visible - e_take).cloned(),
    );
    let para = Paragraph::new(shown).block(Block::default());
    f.render_widget(para, chat_area);

    // 最近输入动态吸附顶部：找到可视窗口下方第一条用户消息，随滚动更新。
    // 向上浏览历史时，pin 始终显示"紧接着窗口下方的用户提问"，提供上下文锚点；
    // 滚到底部（该消息进入可视区）时 pin 自动消失（对标 Claude Code）。
    // 找到最后一条 visual_row < scroll+visible 的用户消息——即当前可视内容
    // 对应的提问。若该提问本身已在可视区内（>= scroll）则不显示 pin。
    let pin_msg: Option<&str> = cache.user_targets.iter()
        .filter_map(|(li, ei)| {
            let vr = cache.offsets.get(*li).copied()?;
            if vr < scroll + visible { Some((vr, *ei)) } else { None }
        })
        .max_by_key(|(vr, _)| *vr)
        .and_then(|(vr, ei)| {
            if vr >= scroll { return None; }
            match &app.chat.entries[ei] {
                ChatEntry::UserMessage { text } => {
                    // strip IDE 上下文前缀（## My request for Wem: 之后才是实际提问）
                    let q = text.split_once("## My request for Wem:
")
                        .map(|(_, rest)| rest)
                        .unwrap_or(text.as_str());
                    Some(q)
                }
                _ => None,
            }
        });
    if let Some(msg) = pin_msg {
        let pin_y = chat_area.y;
        let pin_w = chat_area.width;
        f.render_widget(Clear, Rect { x: chat_area.x, y: pin_y, width: pin_w, height: 1 });
        let first_line = msg.lines().next().unwrap_or("");
        let prefix = "❯ ";
        let prefix_w = UnicodeWidthStr::width(prefix);
        let avail = (pin_w as usize).saturating_sub(prefix_w);
        let truncated = super::text::truncate_width(first_line, avail);
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(prefix, Style::default().fg(theme::success()).add_modifier(Modifier::BOLD)),
                Span::styled(truncated, Style::default().fg(theme::inactive())),
            ])),
            Rect { x: chat_area.x, y: pin_y, width: pin_w, height: 1 },
        );
    }

    // pin 覆盖了顶部行 → 清除该行的 click targets（避免点击穿透到隐藏的内容）
    if pin_msg.is_some() {
        let pin_y = chat_area.y;
        app.chat.thinking_click_rows.retain(|(r, _)| *r != pin_y);
        app.chat.tool_click_rows.retain(|(r, _)| *r != pin_y);
    }

    // Jump to bottom 按钮：底部居中浮动，点击跳回最新（对标 Claude Code）
    app.scroll.jump_to_bottom_btn = None;
    if !app.scroll.auto_follow && scroll + visible < total {
        let btn_y = chat_area.y + chat_area.height.saturating_sub(1);
        let label = " ↓ Jump to bottom ";
        let label_w = UnicodeWidthStr::width(label) as u16;
        let btn_x = chat_area.x + (chat_area.width.saturating_sub(label_w)) / 2;
        let btn_rect = Rect { x: btn_x, y: btn_y, width: label_w, height: 1 };
        f.render_widget(Clear, btn_rect);
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                label,
                Style::default().fg(theme::text()).bg(theme::accent()).add_modifier(Modifier::BOLD),
            ))),
            btn_rect,
        );
        app.scroll.jump_to_bottom_btn = Some(btn_rect);
    }
}

/// (logical_idx, entry_idx)：逻辑行号 → chat entry 的映射（点击定位用）
type LineTarget = (usize, usize);

/// 构建逻辑行（entry → 带 styled span 的 Line）+ 三类折叠/吸附目标。
/// markdown 块在已知宽度下预渲染（word-wrap + 边框），layout 仅做安全网再折行。
struct LogicalLines {
    lines: Vec<Line<'static>>,
    /// thinking 折叠行目标（点击展开/收起）
    thinking_targets: Vec<LineTarget>,
    /// 工具调用折叠行目标（点击展开/收起）
    tool_targets: Vec<LineTarget>,
    /// 用户消息首行目标（顶部吸附 pin 动态定位）
    user_targets: Vec<LineTarget>,
}

// ─── 空对话欢迎卡（新会话首屏引导）────────────────────────────

/// 欢迎卡回答三个问题：我在哪（目录/模型）、能干嘛（直接说话 + 命令 +
/// 知识库）、怎么开始（示例提问）。学 CodeWhale 的居中面板范式（边框 +
/// 标题 + 内衬留白）。纯空状态视图——不进消息流，第一条消息发出即被
/// 真实对话替代。
fn render_welcome(f: &mut Frame, app: &App, area: Rect) {
    if area.height < 12 || area.width < 40 {
        return;
    }
    let accent = Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD);
    let text = Style::default().fg(theme::text());
    let subtle = Style::default().fg(theme::subtle());
    let key = Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD);

    let lines = vec![
        Line::from(Span::styled("✦ 欢迎使用 Wem", accent)),
        Line::from(Span::styled("终端里的 AI 工作台", subtle)),
        Line::raw(""),
        Line::from(vec![
            Span::styled("  目录  ", subtle),
            Span::styled(app.env.working_dir.to_string_lossy().to_string(), text),
        ]),
        Line::from(vec![
            Span::styled("  模型  ", subtle),
            Span::styled(app.env.model.clone(), text),
        ]),
        Line::raw(""),
        Line::from(Span::styled("直接输入对话即可开始，比如：", text)),
        Line::from(Span::styled("  解释这个项目的结构", subtle)),
        Line::from(Span::styled("  帮我找到失败的测试并修复", subtle)),
        Line::raw(""),
        Line::from(vec![
            Span::styled("/help", key),
            Span::styled(" 命令   ", subtle),
            Span::styled("⇥", key),
            Span::styled(" 知识库   ", subtle),
            Span::styled("/config", key),
            Span::styled(" 模型配置", subtle),
        ]),
    ];

    // 居中面板（宽高不够时缩到可用空间），垂直位置居中偏上
    let panel_w = 52.min(area.width.saturating_sub(4));
    let panel_h = (lines.len() as u16 + 4).min(area.height.saturating_sub(2)); // 4 = 上下边框+内衬
    let panel = Rect {
        x: area.x + (area.width.saturating_sub(panel_w)) / 2,
        y: area.y + (area.height.saturating_sub(panel_h)) / 4,
        width: panel_w,
        height: panel_h,
    };
    let block = Block::default()
        .title(Line::from(Span::styled(" Wem ", accent)))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::inactive()))
        .padding(Padding::new(3, 3, 1, 1));
    f.render_widget(Paragraph::new(lines).block(block), panel);
}

fn build_entries_lines(app: &App, width: usize) -> LogicalLines {
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut thinking_targets: Vec<LineTarget> = Vec::new();
    let mut tool_targets: Vec<LineTarget> = Vec::new();
    let mut user_targets: Vec<LineTarget> = Vec::new();

    for (entry_idx, entry) in app.chat.entries.iter().enumerate() {
        match entry {
            ChatEntry::UserMessage { text } => {
                user_targets.push((lines.len(), entry_idx));
                // ❯ 提示符 + 首行文本同行，续行缩进 2。
                // 整块暗背景（USER_MSG_BG）区分用户角色（对标 Claude Code userMessageBackground）。
                let prompt_style = Style::default().fg(theme::success()).add_modifier(Modifier::BOLD).bg(theme::user_msg_bg());
                let text_style = Style::default().fg(theme::text()).bg(theme::user_msg_bg());
                let mut first = true;
                for line in text.lines() {
                    if first {
                        lines.push(Line::from(vec![
                            Span::styled("❯ ", prompt_style),
                            Span::styled(line.to_string(), text_style),
                        ]));
                        first = false;
                    } else {
                        lines.push(Line::from(Span::styled(format!("  {}", line), text_style)));
                    }
                }
                if first {
                    // 空消息：仅 ❯
                    lines.push(Line::from(vec![Span::styled("❯ ", prompt_style)]));
                }
                // 对话单元间距：1 空行（全块统一；工具组从无空行拉宽到 1，即"拉宽一点点"）
                lines.push(Line::raw(""));
            }
            ChatEntry::AssistantText { text, thinking, parsed } => {
                // 已完成的 thinking（glm reasoning / Claude thinking）：默认折叠摘要，点击展开
                if let Some(t) = thinking.as_ref().filter(|t| !t.is_empty()) {
                    let expanded = app.chat.thinking_expanded.contains(&entry_idx);
                    // 标题行始终可点击：折叠时是摘要行，展开时是 "思考（N行）▾" 标题行
                    thinking_targets.push((lines.len(), entry_idx));
                    if expanded {
                        // 展开：淡色斜体全文
                        lines.push(Line::from(vec![
                            Span::styled("∴ ", Style::default().fg(theme::subtle())),
                            Span::styled(
                                format!("思考（{} 行）▾", t.lines().count()),
                                Style::default().fg(theme::subtle()).add_modifier(Modifier::ITALIC),
                            ),
                        ]));
                        for line in t.lines() {
                            lines.push(Line::from(Span::styled(
                                format!("  {}", line),
                                Style::default().fg(theme::subtle()).add_modifier(Modifier::ITALIC),
                            )));
                        }
                        lines.push(Line::raw(""));
                    } else {
                        // 折叠：单行摘要。拼前几行（合并空行）到 ~50 字符 —— 只取首行常是
                        // 标题式开头（如 "13 章核验："）没信息量且多轮重复，拼接后能看到核验了什么。
                        let mut preview = String::new();
                        for line in t.lines() {
                            let l = line.trim();
                            if l.is_empty() {
                                continue;
                            }
                            if !preview.is_empty() {
                                preview.push(' ');
                            }
                            preview.push_str(l);
                            if preview.chars().count() >= 50 {
                                break;
                            }
                        }
                        let total = preview.chars().count();
                        let ellipsis = if total > 50 { "…" } else { "" };
                        preview = preview.chars().take(50).collect();
                        lines.push(Line::from(vec![
                            Span::styled("∴ ", Style::default().fg(theme::subtle())),
                            Span::styled(
                                preview,
                                Style::default().fg(theme::subtle()).add_modifier(Modifier::ITALIC),
                            ),
                            Span::styled(ellipsis, Style::default().fg(theme::subtle())),
                            Span::styled(
                                format!("  ({}行 ▸)", t.lines().count()),
                                Style::default().fg(theme::subtle()),
                            ),
                        ]));
                    }
                }
                // 延迟解析 + 缓存：首次解析走 pulldown-cmark + syntect，后续只走 render
                let parsed_md = parsed.get_or_init(|| {
                    Arc::new(markdown::parse(text))
                });
                let mut md = markdown::render_parsed(parsed_md, (width.saturating_sub(2)).max(20) as u16);
                // 去掉正文前导空行：模型常在 thinking 后换行再写正文（text 以 \n 开头），
                // markdown 会渲染出前导空行，造成 thinking 折叠行和正文之间出现不该有的空隙。
                while md.first().is_some_and(|l| l.spans.iter().all(|s| s.content.is_empty())) {
                    md.remove(0);
                }
                // 助手消息：● gutter（首行）+ 2 空格续行，正文统一从第 3 列开始（对标 Claude Code 圆点标尺）
                for (i, line) in md.iter_mut().enumerate() {
                    let mut spans = std::mem::take(&mut line.spans);
                    let mut prefix = if i == 0 {
                        vec![Span::styled("● ", Style::default().fg(theme::text()))]
                    } else {
                        vec![Span::styled("  ", Style::default())]
                    };
                    prefix.append(&mut spans);
                    line.spans = prefix;
                }
                lines.extend(md);
                // 正文后 1 空行（agent 回复内部统一间距；对话单元由 user 消息 2 空行分隔）
                lines.push(Line::raw(""));
            }
            ChatEntry::SystemInfo { text } => {
                // 系统提示：── 前缀弱化（分隔线角色），内容与正文同列
                lines.push(Line::from(vec![
                    Span::styled("── ", Style::default().fg(theme::subtle())),
                    Span::styled(text.clone(), Style::default().fg(theme::subtle())),
                ]));
                lines.push(Line::raw(""));
            }
            ChatEntry::Error { text } => {
                // 错误：! 前缀 + 内容与正文同列（对齐其它消息类型）
                lines.push(Line::from(vec![
                    Span::styled("! ", Style::default().fg(theme::error()).add_modifier(Modifier::BOLD)),
                    Span::styled(text.clone(), Style::default().fg(theme::error())),
                ]));
                lines.push(Line::raw(""));
            }
            ChatEntry::ToolCard { .. } => {
                // 同类工具组：相邻 ≥2 张同名卡折成一行（点击组行展开逐卡；对齐
                // Claude Code——长任务的连续读文件/搜索不再刷屏）
                if let Some((start, len)) = crate::app::chat::tool_group_at(&app.chat.entries, entry_idx) {
                    if entry_idx == start {
                        // 编辑类工具组（apply_patch）默认展开逐卡显示 diff；
                        // 其他组默认折叠成组行（点击组行展开）
                        let edit = is_edit_tool(
                            match &app.chat.entries[start] {
                                ChatEntry::ToolCard { name, .. } => name.as_str(),
                                _ => "",
                            },
                        );
                        let open = if edit {
                            !app.chat.tool_groups_collapsed.contains(&start)
                        } else {
                            app.chat.tool_groups_open.contains(&start)
                        };
                        tool_targets.push((lines.len(), start));
                        push_tool_group_header(&mut lines, app, start, len, open);
                        if open {
                            // 展开态：逐卡渲染（各卡自带各自的折叠摘要）
                            for i in start..start + len {
                                push_tool_card(&mut lines, &mut tool_targets, app, i, &app.chat.entries[i]);
                            }
                        }
                        lines.push(Line::raw(""));
                    }
                    // 组员卡：组首已统一渲染整组，跳过
                } else {
                    push_tool_card(&mut lines, &mut tool_targets, app, entry_idx, entry);
                    // 工具调用后 1 空行：与下一块分隔
                    lines.push(Line::raw(""));
                }
            }
        }
    }

    LogicalLines { lines, thinking_targets, tool_targets, user_targets }
}

/// 完整逻辑行（entries + streaming）——选区复制时重建全量用（低频操作，
/// 现场构建可接受）；渲染热路径不走这里（走缓存 + streaming 增量）
fn build_logical_lines(app: &App, width: usize) -> LogicalLines {
    let mut built = build_entries_lines(app, width);
    built.lines.extend(build_streaming_lines(app, width));
    built
}

/// 完整视觉行（选区文本提取的数据源；跨窗口选中也能完整复制）。
/// 复制是低频操作，现场重建一次全量
pub fn full_visual(app: &App) -> Vec<Line<'static>> {
    let width = app.scroll.chat_area.width.max(1) as usize;
    let built = build_logical_lines(app, width);
    layout::wrap_lines_with_offsets(&built.lines, width).0
}

/// streaming 块（扩展思考 + 流式正文 + 光标）。render_in_area 每帧独立
/// 构建追加在缓存的 entries 部分之后
fn build_streaming_lines(app: &App, width: usize) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();
    // 扩展思考（淡色斜体，对标 Claude Code AssistantThinkingMessage）
    if !app.chat.streaming_thinking.is_empty() {
        for line in app.chat.streaming_thinking.lines() {
            lines.push(Line::from(Span::styled(
                format!("  {}", line),
                Style::default().fg(theme::subtle()).add_modifier(Modifier::ITALIC),
            )));
        }
        lines.push(Line::raw(""));
    }
    // 流式响应（带光标块）
    if !app.chat.streaming_text.is_empty() {
        let parsed = markdown::parse(&app.chat.streaming_text);
        for line in markdown::render_parsed(&parsed, (width.saturating_sub(2)).max(20) as u16) {
            lines.push(line);
        }
        lines.push(Line::from(Span::styled(" ▍", Style::default().fg(theme::accent()))));
    }
    lines
}

// ─── 工具卡渲染（单卡 + 同类组）────────────────────────────────

/// 同类工具组的组行：状态点 + ▸/▾ + name ×N（+ 失败数 / 进行中耗时）。
/// 点击组行 toggle 整组（target 在调用处登记）
fn push_tool_group_header(lines: &mut Vec<Line<'static>>, app: &App, start: usize, len: usize, open: bool) {
    let mut running = false;
    let mut errors = 0u32;
    let mut name = "";
    for e in &app.chat.entries[start..start + len] {
        if let ChatEntry::ToolCard { name: n, status, .. } = e {
            name = n;
            match status {
                ToolCallStatus::Running => running = true,
                ToolCallStatus::Error => errors += 1,
                ToolCallStatus::Done => {}
            }
        }
    }
    let (dot, color) = if running {
        (super::text::spinner_char(app.tick_frame).to_string(), theme::warning())
    } else if errors > 0 {
        ("●".to_string(), theme::error())
    } else {
        ("●".to_string(), theme::success())
    };
    let arrow = if open { "▾" } else { "▸" };
    let bold = Style::default().fg(color).add_modifier(Modifier::BOLD);
    let mut spans = vec![
        Span::styled(format!("{dot} "), bold),
        Span::styled(format!("{arrow} {name} ×{len}"), bold),
    ];
    // 进行中显示组内最早一张的耗时（整组跑了多久）
    if running
        && let Some(earliest) = app.chat.entries[start..start + len].iter().filter_map(|e| {
            if let ChatEntry::ToolCard { started, .. } = e { Some(*started) } else { None }
        }).min() {
            spans.push(Span::styled(
                format!(" {}", super::text::fmt_elapsed(earliest.elapsed())),
                Style::default().fg(theme::subtle()),
            ));
        }
    if errors > 0 {
        spans.push(Span::styled(format!("  ✗{errors}"), Style::default().fg(theme::error())));
    }
    lines.push(Line::from(spans));
}

/// 单张工具卡：标题行（状态点 + 工具名 + 参数摘要，点击折叠/展开）+
/// 结果区（折叠 = 单行摘要 ▲⎿；展开 = diff 着色或前几行）+ 尾部空行
fn push_tool_card(
    lines: &mut Vec<Line<'static>>,
    tool_targets: &mut Vec<LineTarget>,
    app: &App,
    entry_idx: usize,
    card: &ChatEntry,
) {
    let ChatEntry::ToolCard { name, args_summary, status, result, summary, progress, started, .. } = card else {
        return;
    };
    // 状态点（2 列，对齐助手 ● gutter）：执行中 spinner 帧 + 已耗时 / 完成●绿 / 失败●红
    // + 粗体工具名 + (参数)（对标 Claude Code 一行式工具调用）
    let (dot, dot_color) = match status {
        ToolCallStatus::Running => (super::text::spinner_char(app.tick_frame).to_string(), theme::warning()),
        ToolCallStatus::Done => ("●".to_string(), theme::success()),
        ToolCallStatus::Error => ("●".to_string(), theme::error()),
    };
    // 执行中显示已耗时（长命令一眼看出卡没卡；随 tick 每帧刷新）
    let elapsed_span = if matches!(status, ToolCallStatus::Running) {
        Span::styled(format!(" {}", super::text::fmt_elapsed(started.elapsed())), Style::default().fg(theme::subtle()))
    } else {
        Span::raw("")
    };
    // 标题行可点击 toggle 折叠（有结果才记录点击目标）
    if result.is_some() {
        tool_targets.push((lines.len(), entry_idx));
    }
    lines.push(Line::from(vec![
        Span::styled(format!("{dot} "), Style::default().fg(dot_color).add_modifier(Modifier::BOLD)),
        Span::styled(name.to_string(), Style::default().fg(dot_color).add_modifier(Modifier::BOLD)),
        Span::styled(format!(" ({})", super::text::truncate_bytes(args_summary, 60)), Style::default().fg(theme::subtle())),
        elapsed_span,
    ]));
    // 执行中的进度行（ToolProgress 事件；仅 Running 态显示）
    if matches!(status, ToolCallStatus::Running)
        && let Some(p) = progress
    {
        lines.push(Line::from(vec![
            Span::styled("  ⏳ ", Style::default().fg(theme::warning())),
            Span::styled(super::text::truncate_bytes(p, 80), Style::default().fg(theme::subtle())),
        ]));
    }
    if let Some(res) = result {
        // 编辑类工具默认展开显示 diff（apply_patch）；其他默认折叠
        // （对标 Claude Code：点击标题行展开/收起）
        let expanded = if is_edit_tool(name) {
            !app.chat.tool_collapsed.contains(&entry_idx)
        } else {
            app.chat.tool_expanded.contains(&entry_idx)
        };
        if !expanded {
            // 折叠：单行摘要 "  ▲ <summary>"（▲ = 点击展开；缩进与标题区分层级）。
            // 摘要行也登记为点击目标——用户看到 ▲ 点的是摘要行（标题行在它上面）。
            // 摘要优先用工具自报的 summary（事件字段），历史重建的卡退回按名计算
            let card_summary = summary
                .clone()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| tool_summary(name, res));
            tool_targets.push((lines.len(), entry_idx));
            lines.push(Line::from(vec![
                Span::styled("  ▲ ", Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD)),
                Span::styled(card_summary, Style::default().fg(theme::subtle())),
            ]));
        } else {
            // 展开：完整结果渲染
            let res_style = match status {
                ToolCallStatus::Error => Style::default().fg(theme::error()),
                _ => Style::default().fg(theme::subtle()),
            };
            // 仅编辑类工具做 diff 着色（apply_patch 的结果首行含统计 "+N −M"，
            // 后续是 unified diff）
            let is_diff = name == "apply_patch" && res.lines().count() >= 2;
            if is_diff {
                // 首行摘要（Replaced N...）
                if let Some(first) = res.lines().next() {
                    lines.push(Line::from(vec![
                        Span::styled("  ⎿ ", Style::default().fg(theme::subtle())),
                        Span::styled(first.to_string(), Style::default().fg(theme::subtle())),
                    ]));
                }
                // 变更行全量显示（跳过首行统计 "+N −M"；@@ hunk 头高亮，
                // +/-/空格 行着色）。低饱和暗色背景标出变更区（新增/删除一眼
                // 可辨），背景色值克制不与 user 消息暗背景打架
                for res_line in res.lines().skip(1) {
                    let line_style = if res_line.starts_with("@@") {
                        Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD)
                    } else if res_line.starts_with('+') {
                        Style::default().fg(theme::success()).bg(theme::diff_added_bg())
                    } else if res_line.starts_with('-') {
                        Style::default().fg(theme::error()).bg(theme::diff_deleted_bg())
                    } else {
                        Style::default().fg(theme::inactive())
                    };
                    lines.push(Line::from(vec![
                        Span::styled("  ⎿ ", Style::default().fg(theme::subtle())),
                        Span::styled(res_line.to_string(), line_style),
                    ]));
                }
            } else {
                // 普通工具结果：不做 diff 着色，统一用结果样式
                for res_line in super::text::truncate_bytes(res, 200).lines().take(5) {
                    lines.push(Line::from(vec![
                        Span::styled("  ⎿ ", Style::default().fg(theme::subtle())),
                        Span::styled(res_line.to_string(), res_style),
                    ]));
                }
            }
        }
    }
    // 工具调用后 1 空行：与下一块分隔
    lines.push(Line::raw(""));
}

/// 工具折叠摘要：按工具语义化（避免拿内容首行当摘要——file_read 首行是带行号的内容，
/// 又长又没信息量）。apply_patch 用 diff 统计（+N −M），读/搜类用行数，其余截短首行。
fn tool_summary(name: &str, res: &str) -> String {
    match name {
        "apply_patch" => {
            // diff result：首行说明（"Replaced N occurrence(s)..." / "Applied N hunk(s) in ..."），
            // 第 2 行统计 "+N −M" → 用统计（更短更有信息量）
            let mut it = res.lines();
            let _first = it.next();
            if let Some(stat) = it.next() {
                let s = stat.trim();
                if s.starts_with('+') && s.contains('−') {
                    return s.to_string();
                }
            }
            res.lines().next().unwrap_or("").chars().take(40).collect()
        }
        "file_read" => format!("读取 {} 行", res.lines().count()),
        "grep" => {
            if res.lines().count() == 1 && res.contains("No matches") {
                "无匹配".to_string()
            } else {
                format!("{} 个匹配", res.lines().count())
            }
        }
        "glob" => {
            if res.trim().is_empty() {
                "无匹配文件".to_string()
            } else {
                format!("{} 个文件", res.lines().count())
            }
        }
        _ => res.lines().next().unwrap_or("").chars().take(40).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{App, ChatEntry, ToolCallStatus};
    use crate::memory_daemon::MemoryDaemon;
    use ratatui::layout::Rect;
    use std::collections::HashMap;
    use std::sync::Arc;
    use wem_core::agent::hooks::HookEngine;
    use wem_core::agent::provider::chat_client::ChatClient;
    use wem_core::agent::provider::Provider;
    use wem_core::agent::sessions::SessionManager;
    use wem_core::agent::tools::ToolRegistry;
    use wem_core::knowledge::storage::SqliteStore;
    use wem_core::repo::init_memory_db;

    /// 用 MemoryDaemon（内存实现）构造 App，测试不连网。
    async fn test_app() -> App {
        let db = init_memory_db();
        let store = Arc::new(SqliteStore::new(db.clone()));
        let provider: Arc<dyn Provider> = Arc::new(ChatClient::new(
            wem_core::agent::provider::ClientConfig {
                api_key: "k".into(),
                base_url: "http://localhost".into(),
                model: "test".into(),
                max_tokens: 1000,
                headers: HashMap::new(),
                options: Default::default(),
                vision_models: Default::default(),
            },
        ));
        let info = wem_protocol::provider::ProviderInfo {
            id: "test".into(), name: "test".into(), base_url: "http://localhost".into(),
            wire: wem_protocol::provider::WireApi::Chat,
            api_key: None, env_key: None, reasoning_effort: None,
            thinking_enabled: None, thinking_budget: None, max_tokens: None, temperature: None,
            http_headers: HashMap::new(), env_http_headers: HashMap::new(),
            models: vec![wem_protocol::provider::ModelInfo::Id("test".into())],
        };
        let registry = wem_core::agent::provider::ModelRegistry::from_providers(
            vec![(provider, info)], "test".into(),
        );
        let runtime = Arc::new(SessionManager::with_db(
            db,
            wem_protocol::context::ContextPolicy::default(),
            registry,
            ToolRegistry::new(),
            HookEngine::new(vec![]),
            4,  // max_sub_agents
            300, // idle_timeout_secs
        ));
        let daemon: Arc<dyn crate::daemon_api::DaemonApi> =
            Arc::new(MemoryDaemon::new(runtime, store));
        App::new(daemon, "test".into(), std::env::temp_dir()).await
    }

    #[test]
    fn tool_summary_semantics() {
        // file_read → 行数；编辑类（apply_patch）→ diff 统计；其他 → 首行截短
        assert_eq!(tool_summary("file_read", "  1\thello\n  2\tworld\n"), "读取 2 行");
        assert_eq!(
            tool_summary("apply_patch", "Applied 2 hunk(s) in src/main.rs:\n+3 −1\n@@ -1,5 +1,7 @@"),
            "+3 −1"
        );
        assert_eq!(tool_summary("grep", "a.md:1: x\na.md:2: y"), "2 个匹配");
        assert_eq!(tool_summary("grep", "No matches."), "无匹配");
        assert_eq!(tool_summary("shell_exec", "hello"), "hello");
    }

    #[tokio::test]
    async fn render_fills_tool_click_rows() {
        let mut app = test_app().await;
        app.chat.push_entry(ChatEntry::ToolCard {
            id: "t1".into(), name: "file_read".into(), args_summary: "a.md".into(),
            status: ToolCallStatus::Done, result: Some("  1\thello\n".into()),
            summary: None, progress: None,
            started: std::time::Instant::now(),
        });
        let backend = ratatui::backend::TestBackend::new(80, 30);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|f| render_in_area(f, &mut app, Rect::new(0, 0, 80, 24)))
            .unwrap();
        assert!(!app.chat.tool_click_rows.is_empty(), "真实渲染应填充 tool_click_rows");
        let (row, idx) = app.chat.tool_click_rows[0];
        assert!(!app.chat.tool_expanded.contains(&idx), "初始应折叠");
        app.handle_tool_click(row);
        assert!(app.chat.tool_expanded.contains(&idx), "点击应展开");
    }

    #[tokio::test]
    async fn tool_fold_click_hits_title_and_summary() {
        let mut app = test_app().await;
        app.chat.push_entry(ChatEntry::ToolCard {
            id: "t1".into(), name: "file_read".into(), args_summary: "a.md".into(),
            status: ToolCallStatus::Done, result: Some("  1\thello\n  2\tworld\n".into()),
            summary: None, progress: None,
            started: std::time::Instant::now(),
        });
        let LogicalLines { lines: logical, tool_targets, .. } = build_logical_lines(&app, 80);
        // 标题行 + 折叠摘要行都应登记为点击目标
        assert_eq!(tool_targets.len(), 2, "标题行 + 摘要行都应可点击: {tool_targets:?}");
        assert_eq!(tool_targets[0].1, 0);
        assert_eq!(tool_targets[1].1, 0);

        // 模拟 render_in_area 的 tool_click_rows 填充
        let (_visual, line_offsets) = layout::wrap_lines_with_offsets(&logical, 80);
        app.scroll.chat_area = Rect::new(0, 0, 80, 24);
        app.chat.tool_click_rows.clear();
        for (logical_idx, entry_idx) in &tool_targets {
            if let Some(&visual_row) = line_offsets.get(*logical_idx) {
                app.chat.tool_click_rows.push((visual_row as u16, *entry_idx));
            }
        }
        assert_eq!(app.chat.tool_click_rows.len(), 2);

        assert!(!app.chat.tool_expanded.contains(&0), "默认折叠");
        // 点摘要行 → 展开
        let (summary_row, _) = app.chat.tool_click_rows[1];
        app.handle_tool_click(summary_row);
        assert!(app.chat.tool_expanded.contains(&0), "点摘要行应展开");
        // 点标题行 → 收起
        let (title_row, _) = app.chat.tool_click_rows[0];
        app.handle_tool_click(title_row);
        assert!(!app.chat.tool_expanded.contains(&0), "点标题行应收起");
    }

    #[tokio::test]
    async fn layout_cache_key_tracks_content_version() {
        let mut app = test_app().await;
        app.chat.push_entry(ChatEntry::SystemInfo { text: "hi".into() });
        let backend = ratatui::backend::TestBackend::new(80, 20);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|f| render_in_area(f, &mut app, Rect::new(0, 0, 80, 16)))
            .unwrap();
        // 渲染后缓存键存在且与当前状态一致（version/width 对得上）
        let cached = app.chat.layout.key.clone().expect("渲染后应有缓存键");
        assert_eq!(cached.version, app.chat.version);
        assert_eq!(cached.width, 80);
        // 内容变化（push / toggle）→ version 前进 → 缓存键过期（下帧重建）
        app.chat.push_entry(ChatEntry::SystemInfo { text: "again".into() });
        assert_ne!(cached.version, app.chat.version);
    }

    #[tokio::test]
    async fn same_name_tools_collapse_into_group_row() {
        let mut app = test_app().await;
        for (i, file) in ["a.md", "b.md", "c.md"].iter().enumerate() {
            app.chat.push_entry(ChatEntry::ToolCard {
                id: format!("t{i}"), name: "file_read".into(), args_summary: file.to_string(),
                status: ToolCallStatus::Done, result: Some("  1\thello\n".into()),
                summary: None, progress: None,
                started: std::time::Instant::now(),
            });
        }
        // 默认折叠：一行组头（×3），唯一 target 指向组首
        let LogicalLines { lines, tool_targets, .. } = build_logical_lines(&app, 80);
        let group_line = lines.iter().find(|l| l.spans.iter().any(|s| s.content.contains("×3")))
            .expect("应渲染组行 ×3");
        assert!(group_line.spans.iter().any(|s| s.content.contains("file_read")));
        assert_eq!(tool_targets.len(), 1, "折叠时只有组行可点击: {tool_targets:?}");
        assert_eq!(tool_targets[0].1, 0);

        // toggle 组 → 展开逐卡（组头 + 3 张卡各自的标题/摘要 target）
        app.chat.tool_groups_open.insert(0);
        let LogicalLines { tool_targets, .. } = build_logical_lines(&app, 80);
        assert_eq!(tool_targets.len(), 7, "组头 1 + 每卡 2（标题+摘要）: {tool_targets:?}");
    }

    #[tokio::test]
    async fn thinking_fold_directly_followed_by_text() {
        let mut app = test_app().await;
        app.chat.push_entry(ChatEntry::AssistantText {
            text: "16 章核验结果。".into(),
            thinking: Some("16 章核验结果：\n结论一\n结论二".into()),
            parsed: std::cell::OnceCell::new(),
        });
        let LogicalLines { lines: logical, .. } = build_logical_lines(&app, 80);
        let rows: Vec<String> = logical.iter().map(|l| l.to_string()).collect();
        let thinking_idx = rows.iter().position(|r| r.contains("∴")).expect("应有 thinking 折叠行");
        let text_idx = rows.iter().position(|r| r.contains("16 章核验结果。")).expect("应有正文");
        assert_eq!(thinking_idx + 1, text_idx, "thinking 折叠行后应直接是正文（无空行）");
    }

    /// /compact 不得阻塞主循环：后台执行 + 结果回传 + 重复触发保护。
    /// 新会话无消息 → daemon 报「消息太少」→ 展示 compact 失败原因
    /// （回归：旧实现主循环同步 await LLM 摘要，画面冻结变白）。
    #[tokio::test]
    async fn compact_runs_in_background_and_reports_result() {
        let mut app = test_app().await;

        app.do_compact();
        assert!(app.compact_result_rx.is_some(), "后台任务应挂起结果通道");
        assert!(
            app.chat.entries.iter().any(|e| matches!(
                e,
                ChatEntry::SystemInfo { text } if text.contains("正在压缩")
            )),
            "应入列压缩中提示"
        );

        // 重复触发：不叠任务，提示已在后台
        app.do_compact();
        assert!(
            app.chat.entries.iter().any(|e| matches!(
                e,
                ChatEntry::SystemInfo { text } if text.contains("已在后台")
            )),
            "压缩进行中重复触发应提示"
        );

        // 轮询消费后台结果（新会话消息数 ≤ keep_tail → daemon 返回 Err）
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                app.consume_compact_result();
                if app.compact_result_rx.is_none() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("compact 后台结果应在 5s 内到达");

        assert!(app.compact_result_rx.is_none(), "结果消费后通道应清空");
        assert!(
            app.chat.entries.iter().any(|e| matches!(
                e,
                ChatEntry::Error { text } if text.starts_with("compact 失败")
            )),
            "压缩失败原因应展示（不再静默假成功）"
        );
    }

}
