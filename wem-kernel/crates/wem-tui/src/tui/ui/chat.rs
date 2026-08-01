//! 聊天区渲染 —— 对话条目、流式文本、工具卡片
//!
//! 渲染流程（方向 2/3 合并方案）：
//! 1. `build_logical_lines` 把 entries/streaming 转成带样式的逻辑行（保留各 entry 样式逻辑）
//! 2. `layout::wrap_lines` 按终端宽度 wrap 成视觉行 —— 解决 Paragraph::wrap 拿不到真实行数的问题
//! 3. 按 scroll 取 `[scroll, scroll+visible)` 虚拟窗口渲染（长对话只绘制可见行）
//! 4. 边缘 ▲/▼ 指示上方/下方仍有未显示内容（对标 Claude Code）
//!
//! 配色统一走 `theme`（对标 Claude Code 语义化真彩色）。

use std::sync::Arc;

use ratatui::{
    Frame,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};
use ratatui::layout::Rect;

use crate::tui::app::{App, ChatEntry, ToolCallStatus, spinner_char};
use super::{layout, markdown, theme};

pub fn render_in_area(f: &mut Frame, app: &mut App, chat_area: Rect) {
    // 记录聊天区矩形，供鼠标选区坐标映射（终端 cell → 绝对视觉行）
    app.chat_area = chat_area;
    let width = chat_area.width.max(1) as usize;
    let visible = chat_area.height.max(1) as usize;

    // ① 逻辑行 + 折叠点击目标（thinking / 工具调用，markdown 在已知宽度下预渲染）
    let (logical, thinking_targets, tool_targets) = build_logical_lines(app, width);
    // ② 视觉行 + 每个逻辑行的视觉起始偏移（供点击映射算 abs_row）
    let (visual, line_offsets) = layout::wrap_lines_with_offsets(&logical, width);
    // 缓存视觉行：选区文本提取的数据源（buffer 只含可见行，跨窗口选中需完整视觉行）
    app.chat_visual = visual.clone();
    let total = visual.len();

    // ③ 滚动偏移：auto_scroll 贴底；手动滚动 clamp 到 [0, max_scroll]
    let max_scroll = total.saturating_sub(visible);
    // 到底恢复跟随（对标 Claude Code：滚回底部即重新粘最新）
    if !app.auto_scroll && max_scroll > 0 && app.scroll_offset >= max_scroll {
        app.auto_scroll = true;
    }
    let scroll = if app.auto_scroll {
        max_scroll
    } else {
        app.scroll_offset.min(max_scroll)
    };
    app.scroll_offset = scroll; // 同步 clamp，避免越界

    // 记录本帧 thinking 折叠行在终端的位置（供鼠标点击命中）。仅记录可见行。
    app.thinking_click_rows.clear();
    for (logical_idx, entry_idx) in &thinking_targets {
        if let Some(&visual_row) = line_offsets.get(*logical_idx) {
            let abs = scroll + visual_row;
            if abs < scroll + visible {
                let term_row = chat_area.y + (abs - scroll) as u16;
                app.thinking_click_rows.push((term_row, *entry_idx));
            }
        }
    }
    // 工具调用折叠行同理（标题行可点击 toggle）
    app.tool_click_rows.clear();
    for (logical_idx, entry_idx) in &tool_targets {
        if let Some(&visual_row) = line_offsets.get(*logical_idx) {
            let abs = scroll + visual_row;
            if abs < scroll + visible {
                let term_row = chat_area.y + (abs - scroll) as u16;
                app.tool_click_rows.push((term_row, *entry_idx));
            }
        }
    }

    // 虚拟窗口：只取可见行
    let shown: Vec<Line> = visual.into_iter().skip(scroll).take(visible).collect();
    let para = Paragraph::new(shown).block(Block::default());
    f.render_widget(para, chat_area);

    // ④ 滚动指示：上方/下方还有未显示内容时，在对应角落叠淡色箭头
    let ind_style = Style::default().fg(theme::SUBTLE);
    if scroll > 0 {
        f.render_widget(
            Paragraph::new(Line::from(Span::styled("▲", ind_style))),
            Rect { x: chat_area.x, y: chat_area.y, width: 1, height: 1 },
        );
    }
    if scroll + visible < total {
        let by = chat_area.y + chat_area.height.saturating_sub(1);
        f.render_widget(
            Paragraph::new(Line::from(Span::styled("▼", ind_style))),
            Rect { x: chat_area.x, y: by, width: 1, height: 1 },
        );
    }
}

/// 构建逻辑行（entry → 带 styled span 的 Line）。
/// markdown 块在已知宽度下预渲染（word-wrap + 边框），layout 仅做安全网再折行。
fn build_logical_lines(
    app: &App,
    width: usize,
) -> (Vec<Line<'static>>, Vec<(usize, usize)>, Vec<(usize, usize)>) {
    let mut lines: Vec<Line<'static>> = Vec::new();
    // thinking 折叠行的 (logical_idx, entry_idx)，供点击映射
    let mut thinking_targets: Vec<(usize, usize)> = Vec::new();
    // 工具调用折叠行的 (logical_idx, entry_idx)
    let mut tool_targets: Vec<(usize, usize)> = Vec::new();

    for (entry_idx, entry) in app.entries.iter().enumerate() {
        match entry {
            ChatEntry::UserMessage { text } => {
                // ❯ 提示符 + 首行文本同行，续行缩进 2。
                // 整块暗背景（USER_MSG_BG）区分用户角色（对标 Claude Code userMessageBackground）。
                let prompt_style = Style::default().fg(theme::SUCCESS).add_modifier(Modifier::BOLD).bg(theme::USER_MSG_BG);
                let text_style = Style::default().fg(theme::TEXT).bg(theme::USER_MSG_BG);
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
                // 对话单元间距：2 空行分隔（宽松阅读感，对标 Claude Code 段落间距）
                lines.push(Line::raw(""));
                lines.push(Line::raw(""));
            }
            ChatEntry::AssistantText { text, thinking, parsed } => {
                // 已完成的 thinking（glm reasoning / Claude thinking）：默认折叠摘要，点击展开
                if let Some(t) = thinking.as_ref().filter(|t| !t.is_empty()) {
                    let expanded = app.thinking_expanded.contains(&entry_idx);
                    // 标题行始终可点击：折叠时是摘要行，展开时是 "思考（N行）▼" 标题行
                    thinking_targets.push((lines.len(), entry_idx));
                    if expanded {
                        // 展开：淡色斜体全文
                        lines.push(Line::from(vec![
                            Span::styled("  ∴ ", Style::default().fg(theme::SUBTLE)),
                            Span::styled(
                                format!("思考（{} 行）▼", t.lines().count()),
                                Style::default().fg(theme::SUBTLE).add_modifier(Modifier::ITALIC),
                            ),
                        ]));
                        for line in t.lines() {
                            lines.push(Line::from(Span::styled(
                                format!("  {}", line),
                                Style::default().fg(theme::SUBTLE).add_modifier(Modifier::ITALIC),
                            )));
                        }
                        lines.push(Line::raw(""));
                    } else {
                        // 折叠：单行摘要
                        let preview: String = t.lines().next().unwrap_or("").trim().chars().take(60).collect();
                        let ellipsis = if t.lines().next().unwrap_or("").chars().count() > 60 { "…" } else { "" };
                        lines.push(Line::from(vec![
                            Span::styled("  ∴ ", Style::default().fg(theme::SUBTLE)),
                            Span::styled(
                                preview,
                                Style::default().fg(theme::SUBTLE).add_modifier(Modifier::ITALIC),
                            ),
                            Span::styled(ellipsis, Style::default().fg(theme::SUBTLE)),
                            Span::styled(
                                format!("  ({}行 ▶)", t.lines().count()),
                                Style::default().fg(theme::SUBTLE),
                            ),
                        ]));
                    }
                }
                // 延迟解析 + 缓存：首次解析走 pulldown-cmark + syntect，后续只走 render
                let parsed_md = parsed.get_or_init(|| {
                    Arc::new(markdown::parse(text))
                });
                let mut md = markdown::render_parsed(parsed_md, (width.saturating_sub(2)).max(20) as u16);
                // 助手消息：● gutter（首行）+ 2 空格续行，正文统一从第 3 列开始（对标 Claude Code 圆点标尺）
                for (i, line) in md.iter_mut().enumerate() {
                    let mut spans = std::mem::take(&mut line.spans);
                    let mut prefix = if i == 0 {
                        vec![Span::styled("● ", Style::default().fg(theme::TEXT))]
                    } else {
                        vec![Span::styled("  ", Style::default())]
                    };
                    prefix.append(&mut spans);
                    line.spans = prefix;
                }
                lines.extend(md);
                // 对话单元间距：2 空行分隔
                lines.push(Line::raw(""));
                lines.push(Line::raw(""));
            }
            ChatEntry::SystemInfo { text } => {
                lines.push(Line::from(vec![
                    Span::styled(" ── ", Style::default().fg(theme::SUBTLE)),
                    Span::styled(text.clone(), Style::default().fg(theme::SUBTLE)),
                ]));
                lines.push(Line::raw(""));
            }
            ChatEntry::Error { text } => {
                lines.push(Line::from(vec![
                    Span::styled(" ! ", Style::default().fg(theme::ERROR).add_modifier(Modifier::BOLD)),
                    Span::styled(text.clone(), Style::default().fg(theme::ERROR)),
                ]));
                lines.push(Line::raw(""));
            }
            ChatEntry::ToolCard { name, args_summary, status, result, .. } => {
                // 状态点（2 列，对齐助手 ● gutter）：执行中 spinner 帧 / 完成●绿 / 失败●红
                // + 粗体工具名 + (参数)（对标 Claude Code 一行式工具调用）
                let (dot, dot_color) = match status {
                    ToolCallStatus::Running => (spinner_char(app.tick_frame).to_string(), theme::WARNING),
                    ToolCallStatus::Done => ("●".to_string(), theme::SUCCESS),
                    ToolCallStatus::Error => ("●".to_string(), theme::ERROR),
                };
                // 标题行可点击 toggle 折叠（有结果才记录点击目标）
                if result.is_some() {
                    tool_targets.push((lines.len(), entry_idx));
                }
                lines.push(Line::from(vec![
                    Span::styled(format!("{dot} "), Style::default().fg(dot_color).add_modifier(Modifier::BOLD)),
                    Span::styled(name.to_string(), Style::default().fg(dot_color).add_modifier(Modifier::BOLD)),
                    Span::styled(format!(" ({})", truncate_str(args_summary, 60)), Style::default().fg(theme::SUBTLE)),
                ]));
                if let Some(res) = result {
                    // 工具调用默认折叠（对标 Claude Code：点击标题行展开/收起）
                    let expanded = app.tool_expanded.contains(&entry_idx);
                    if !expanded {
                        // 折叠：单行摘要 "▲ ⎿ <summary>"（▲ = 点击展开）
                        lines.push(Line::from(vec![
                            Span::styled("▲ ⎿ ", Style::default().fg(theme::ACCENT).add_modifier(Modifier::BOLD)),
                            Span::styled(tool_summary(res), Style::default().fg(theme::SUBTLE)),
                        ]));
                    } else {
                    // 展开：完整结果渲染
                    let res_style = match status {
                        ToolCallStatus::Error => Style::default().fg(theme::ERROR),
                        _ => Style::default().fg(theme::SUBTLE),
                    };
                    // 仅 file_edit 类工具才做 diff 着色（首行含统计 "+N −M"）
                    let is_diff = name == "file_edit" && res.lines().count() >= 2;
                    if is_diff {
                        // 首行摘要（Replaced N...）
                        if let Some(first) = res.lines().next() {
                            lines.push(Line::from(vec![
                                Span::styled("  ⎿ ", Style::default().fg(theme::SUBTLE)),
                                Span::styled(first.to_string(), Style::default().fg(theme::SUBTLE)),
                            ]));
                        }
                        // 变更行（跳过首行统计 "+N −M"；@@ hunk 头高亮，+/-/空格 行着色）
                        for res_line in res.lines().skip(1).take(8) {
                            let line_style = if res_line.starts_with("@@") {
                                Style::default().fg(theme::ACCENT).add_modifier(Modifier::BOLD)
                            } else if res_line.starts_with('+') {
                                Style::default().fg(theme::SUCCESS).bg(theme::DIFF_ADDED_BG)
                            } else if res_line.starts_with('-') {
                                Style::default().fg(theme::ERROR).bg(theme::DIFF_DELETED_BG)
                            } else {
                                Style::default().fg(theme::INACTIVE)
                            };
                            lines.push(Line::from(vec![
                                Span::styled("  ⎿ ", Style::default().fg(theme::SUBTLE)),
                                Span::styled(res_line.to_string(), line_style),
                            ]));
                        }
                        let shown = res.lines().skip(1).take(8).count();
                        let total = res.lines().skip(1).count();
                        if total > shown {
                            lines.push(Line::from(Span::styled(
                                format!("  ⎿ ... {} more lines", total - shown),
                                Style::default().fg(theme::SUBTLE),
                            )));
                        }
                    } else {
                        // 普通工具结果：不做 diff 着色，统一用结果样式
                        for res_line in truncate_str(res, 200).lines().take(5) {
                            lines.push(Line::from(vec![
                                Span::styled("  ⎿ ", Style::default().fg(theme::SUBTLE)),
                                Span::styled(res_line.to_string(), res_style),
                            ]));
                        }
                    }
                    }
                }
            }
        }
    }

    // 扩展思考（淡色斜体，在文本前，对标 Claude Code AssistantThinkingMessage）
    if !app.streaming_thinking.is_empty() {
        for line in app.streaming_thinking.lines() {
            lines.push(Line::from(Span::styled(
                format!("  {}", line),
                Style::default().fg(theme::SUBTLE).add_modifier(Modifier::ITALIC),
            )));
        }
        lines.push(Line::raw(""));
    }

    // 流式响应（带光标块）—— 流式文本不缓存（持续变化）
    if !app.streaming_text.is_empty() {
        let parsed = markdown::parse(&app.streaming_text);
        for line in markdown::render_parsed(&parsed, (width.saturating_sub(2)).max(20) as u16) {
            lines.push(line);
        }
        lines.push(Line::from(Span::styled(" ▍", Style::default().fg(theme::ACCENT))));
    }

    // 空状态欢迎界面（首次启动）
    if app.entries.is_empty() && app.streaming_text.is_empty() {
        lines.push(Line::raw(""));
        lines.push(Line::raw(""));
        // 品牌标题
        lines.push(Line::from(Span::styled(
            "  wem agent",
            Style::default().fg(theme::ACCENT).add_modifier(Modifier::BOLD),
        )));
        lines.push(Line::raw(""));
        // 引导提示
        lines.push(Line::from(Span::styled(
            "  问我任何问题，或输入命令开始",
            Style::default().fg(theme::TEXT),
        )));
        lines.push(Line::raw(""));
        let hint_style = Style::default().fg(theme::SUBTLE);
        let key_style = Style::default().fg(theme::INACTIVE).add_modifier(Modifier::BOLD);
        lines.push(Line::from(vec![
            Span::styled("  ", hint_style),
            Span::styled("/help", key_style),
            Span::styled(" 查看命令    ", hint_style),
            Span::styled("Shift+Enter", key_style),
            Span::styled(" 换行    ", hint_style),
            Span::styled("Shift+Tab", key_style),
            Span::styled(" 切换权限模式", hint_style),
        ]));
        lines.push(Line::raw(""));
    }

    (lines, thinking_targets, tool_targets)
}

/// 工具折叠摘要：diff 类（file_edit）取统计行（`+N −M`，result 第 2 行），其余取首行。
fn tool_summary(res: &str) -> String {
    let mut it = res.lines();
    let Some(first) = it.next() else { return String::new() };
    // file_edit result：首行 "Replaced N occurrence(s)...", 第 2 行统计 "+N −M" → 用统计
    if let Some(second) = it.next() {
        let stat = second.trim();
        if stat.starts_with('+') && stat.contains('−') {
            return stat.to_string();
        }
    }
    first.chars().take(60).collect()
}

fn truncate_str(s: &str, max: usize) -> String {
    if s.len() > max {
        format!("{}...", &s[..s.floor_char_boundary(max)])
    } else {
        s.to_string()
    }
}
