//! 聊天区渲染 —— 对话条目、流式文本、工具卡片
//!
//! 渲染流程（方向 2/3 合并方案）：
//! 1. `build_logical_lines` 把 entries/streaming 转成带样式的逻辑行（保留各 entry 样式逻辑）
//! 2. `layout::wrap_lines` 按终端宽度 wrap 成视觉行 —— 解决 Paragraph::wrap 拿不到真实行数的问题
//! 3. 按 scroll 取 `[scroll, scroll+visible)` 虚拟窗口渲染（长对话只绘制可见行）
//! 4. 边缘 ▲/▼ 指示上方/下方仍有未显示内容；滚动脱离最新内容时，
//!    底部浮动 Jump to bottom 按钮 + 顶部吸附最近用户消息（对标 Claude Code）
//!
//! 配色统一走 `theme`（对标 Claude Code 语义化真彩色）。

use std::sync::Arc;

use ratatui::{
    Frame,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
};
use ratatui::layout::Rect;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::tui::app::{App, ChatEntry, ToolCallStatus, spinner_char};
use super::{layout, markdown, theme};

pub fn render_in_area(f: &mut Frame, app: &mut App, chat_area: Rect) {
    // 记录聊天区矩形，供鼠标选区坐标映射（终端 cell → 绝对视觉行）
    app.chat_area = chat_area;
    let width = chat_area.width.max(1) as usize;
    let visible = chat_area.height.max(1) as usize;

    // ① 逻辑行 + 折叠点击目标（thinking / 工具调用，markdown 在已知宽度下预渲染）
    let (logical, thinking_targets, tool_targets, user_targets) = build_logical_lines(app, width);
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
    // visual_row 来自 line_offsets，是内容绝对视觉行索引（0 = 内容顶部），无需再加 scroll；
    // 可见窗口为 [scroll, scroll+visible)，映射到终端行 chat_area.y + (visual_row − scroll)。
    app.thinking_click_rows.clear();
    for (logical_idx, entry_idx) in &thinking_targets {
        if let Some(&visual_row) = line_offsets.get(*logical_idx) {
            if visual_row >= scroll && visual_row < scroll + visible {
                let term_row = chat_area.y + (visual_row - scroll) as u16;
                app.thinking_click_rows.push((term_row, *entry_idx));
            }
        }
    }
    // 工具调用折叠行同理（标题行可点击 toggle）
    app.tool_click_rows.clear();
    for (logical_idx, entry_idx) in &tool_targets {
        if let Some(&visual_row) = line_offsets.get(*logical_idx) {
            if visual_row >= scroll && visual_row < scroll + visible {
                let term_row = chat_area.y + (visual_row - scroll) as u16;
                app.tool_click_rows.push((term_row, *entry_idx));
            }
        }
    }

    // 虚拟窗口：只取可见行
    let shown: Vec<Line> = visual.into_iter().skip(scroll).take(visible).collect();
    let para = Paragraph::new(shown).block(Block::default());
    f.render_widget(para, chat_area);

    // 最近输入动态吸附顶部：找到可视窗口下方第一条用户消息，随滚动更新。
    // 向上浏览历史时，pin 始终显示"紧接着窗口下方的用户提问"，提供上下文锚点；
    // 滚到底部（该消息进入可视区）时 pin 自动消失（对标 Claude Code）。
    // 找到最后一条 visual_row < scroll+visible 的用户消息——即当前可视内容
    // 对应的提问。若该提问本身已在可视区内（>= scroll）则不显示 pin。
    let pin_msg: Option<&str> = user_targets.iter()
        .filter_map(|(li, ei)| {
            let vr = line_offsets.get(*li).copied()?;
            if vr < scroll + visible { Some((vr, *ei)) } else { None }
        })
        .max_by_key(|(vr, _)| *vr)
        .and_then(|(vr, ei)| {
            if vr >= scroll { return None; }
            match &app.entries[ei] {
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
        let truncated = truncate_width(first_line, avail);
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
        app.thinking_click_rows.retain(|(r, _)| *r != pin_y);
        app.tool_click_rows.retain(|(r, _)| *r != pin_y);
    }

    // Jump to bottom 按钮：底部居中浮动，点击跳回最新（对标 Claude Code）
    app.jump_to_bottom_btn = None;
    if !app.auto_scroll && scroll + visible < total {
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
        app.jump_to_bottom_btn = Some(btn_rect);
    }
}

/// 构建逻辑行（entry → 带 styled span 的 Line）。
/// markdown 块在已知宽度下预渲染（word-wrap + 边框），layout 仅做安全网再折行。
fn build_logical_lines(
    app: &App,
    width: usize,
) -> (Vec<Line<'static>>, Vec<(usize, usize)>, Vec<(usize, usize)>, Vec<(usize, usize)>) {
    let mut lines: Vec<Line<'static>> = Vec::new();
    // thinking 折叠行的 (logical_idx, entry_idx)，供点击映射
    let mut thinking_targets: Vec<(usize, usize)> = Vec::new();
    // 工具调用折叠行的 (logical_idx, entry_idx)
    let mut tool_targets: Vec<(usize, usize)> = Vec::new();
    // 用户消息首行的 (logical_idx, entry_idx)，供顶部吸附 pin 动态定位
    let mut user_targets: Vec<(usize, usize)> = Vec::new();

    for (entry_idx, entry) in app.entries.iter().enumerate() {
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
                    let expanded = app.thinking_expanded.contains(&entry_idx);
                    // 标题行始终可点击：折叠时是摘要行，展开时是 "思考（N行）▼" 标题行
                    thinking_targets.push((lines.len(), entry_idx));
                    if expanded {
                        // 展开：淡色斜体全文
                        lines.push(Line::from(vec![
                            Span::styled("  ∴ ", Style::default().fg(theme::subtle())),
                            Span::styled(
                                format!("思考（{} 行）▼", t.lines().count()),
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
                            Span::styled("  ∴ ", Style::default().fg(theme::subtle())),
                            Span::styled(
                                preview,
                                Style::default().fg(theme::subtle()).add_modifier(Modifier::ITALIC),
                            ),
                            Span::styled(ellipsis, Style::default().fg(theme::subtle())),
                            Span::styled(
                                format!("  ({}行 ▶)", t.lines().count()),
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
                // 去掉正文**前导**空行：模型常在 thinking 后换行再写正文（text 以 \n 开头），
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
                lines.push(Line::from(vec![
                    Span::styled(" ── ", Style::default().fg(theme::subtle())),
                    Span::styled(text.clone(), Style::default().fg(theme::subtle())),
                ]));
                lines.push(Line::raw(""));
            }
            ChatEntry::Error { text } => {
                lines.push(Line::from(vec![
                    Span::styled(" ! ", Style::default().fg(theme::error()).add_modifier(Modifier::BOLD)),
                    Span::styled(text.clone(), Style::default().fg(theme::error())),
                ]));
                lines.push(Line::raw(""));
            }
            ChatEntry::ToolCard { name, args_summary, status, result, .. } => {
                // 状态点（2 列，对齐助手 ● gutter）：执行中 spinner 帧 / 完成●绿 / 失败●红
                // + 粗体工具名 + (参数)（对标 Claude Code 一行式工具调用）
                let (dot, dot_color) = match status {
                    ToolCallStatus::Running => (spinner_char(app.tick_frame).to_string(), theme::warning()),
                    ToolCallStatus::Done => ("●".to_string(), theme::success()),
                    ToolCallStatus::Error => ("●".to_string(), theme::error()),
                };
                // 标题行可点击 toggle 折叠（有结果才记录点击目标）
                if result.is_some() {
                    tool_targets.push((lines.len(), entry_idx));
                }
                lines.push(Line::from(vec![
                    Span::styled(format!("{dot} "), Style::default().fg(dot_color).add_modifier(Modifier::BOLD)),
                    Span::styled(name.to_string(), Style::default().fg(dot_color).add_modifier(Modifier::BOLD)),
                    Span::styled(format!(" ({})", truncate_str(args_summary, 60)), Style::default().fg(theme::subtle())),
                ]));
                if let Some(res) = result {
                    // 工具调用默认折叠（对标 Claude Code：点击标题行展开/收起）
                    let expanded = app.tool_expanded.contains(&entry_idx);
                    if !expanded {
                        // 折叠：单行摘要 "▲ ⎿ <summary>"（▲ = 点击展开）。
                        // 摘要行也登记为点击目标——用户看到 ▲ 点的是摘要行（标题行在它上面）
                        tool_targets.push((lines.len(), entry_idx));
                        lines.push(Line::from(vec![
                            Span::styled("▲ ⎿ ", Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD)),
                            Span::styled(tool_summary(name, res), Style::default().fg(theme::subtle())),
                        ]));
                    } else {
                    // 展开：完整结果渲染
                    let res_style = match status {
                        ToolCallStatus::Error => Style::default().fg(theme::error()),
                        _ => Style::default().fg(theme::subtle()),
                    };
                    // 仅 file_edit 类工具才做 diff 着色（首行含统计 "+N −M"）
                    let is_diff = name == "file_edit" && res.lines().count() >= 2;
                    if is_diff {
                        // 首行摘要（Replaced N...）
                        if let Some(first) = res.lines().next() {
                            lines.push(Line::from(vec![
                                Span::styled("  ⎿ ", Style::default().fg(theme::subtle())),
                                Span::styled(first.to_string(), Style::default().fg(theme::subtle())),
                            ]));
                        }
                        // 变更行（跳过首行统计 "+N −M"；@@ hunk 头高亮，+/-/空格 行着色）
                        for res_line in res.lines().skip(1).take(8) {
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
                        let shown = res.lines().skip(1).take(8).count();
                        let total = res.lines().skip(1).count();
                        if total > shown {
                            lines.push(Line::from(Span::styled(
                                format!("  ⎿ ... {} more lines", total - shown),
                                Style::default().fg(theme::subtle()),
                            )));
                        }
                    } else {
                        // 普通工具结果：不做 diff 着色，统一用结果样式
                        for res_line in truncate_str(res, 200).lines().take(5) {
                            lines.push(Line::from(vec![
                                Span::styled("  ⎿ ", Style::default().fg(theme::subtle())),
                                Span::styled(res_line.to_string(), res_style),
                            ]));
                        }
                    }
                    }
                }
                // 工具调用后 1 空行：与下一块分隔（工具组内也轻分隔，避免与下一轮 thinking 粘连）
                lines.push(Line::raw(""));
            }
        }
    }

    // 扩展思考（淡色斜体，在文本前，对标 Claude Code AssistantThinkingMessage）
    if !app.streaming_thinking.is_empty() {
        for line in app.streaming_thinking.lines() {
            lines.push(Line::from(Span::styled(
                format!("  {}", line),
                Style::default().fg(theme::subtle()).add_modifier(Modifier::ITALIC),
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
        lines.push(Line::from(Span::styled(" ▍", Style::default().fg(theme::accent()))));
    }

    // 空状态欢迎界面（首次启动）
    if app.entries.is_empty() && app.streaming_text.is_empty() {
        lines.push(Line::raw(""));
        lines.push(Line::raw(""));
        // 品牌标题
        lines.push(Line::from(Span::styled(
            "  wem agent",
            Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD),
        )));
        lines.push(Line::raw(""));
        // 引导提示
        lines.push(Line::from(Span::styled(
            "  问我任何问题，或输入命令开始",
            Style::default().fg(theme::text()),
        )));
        lines.push(Line::raw(""));
        let hint_style = Style::default().fg(theme::subtle());
        let key_style = Style::default().fg(theme::inactive()).add_modifier(Modifier::BOLD);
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

    (lines, thinking_targets, tool_targets, user_targets)
}

/// 工具折叠摘要：按工具语义化（避免拿内容首行当摘要——file_read 首行是带行号的内容，
/// 又长又没信息量）。file_edit 用 diff 统计（`+N −M`），读/搜类用行数，其余截短首行。
fn tool_summary(name: &str, res: &str) -> String {
    match name {
        "file_edit" => {
            // diff result：首行 "Replaced N occurrence(s)...", 第 2 行统计 "+N −M" → 用统计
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

fn truncate_str(s: &str, max: usize) -> String {
    if s.len() > max {
        format!("{}...", &s[..s.floor_char_boundary(max)])
    } else {
        s.to_string()
    }
}

/// 按显示宽度截断字符串（CJK/emoji 宽度 2 计），超宽追加 …（1 宽度）。
fn truncate_width(s: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if UnicodeWidthStr::width(s) <= max_width {
        return s.to_string();
    }
    let mut out = String::new();
    let mut w = 0;
    for c in s.chars() {
        let cw = UnicodeWidthChar::width(c).unwrap_or(0);
        if w + cw + 1 > max_width {
            out.push('…');
            break;
        }
        out.push(c);
        w += cw;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::app::{App, ChatEntry, ToolCallStatus};
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::layout::Rect;
    use std::collections::HashMap;
    use std::sync::Arc;
    use wem_core::agent::hooks::HookEngine;
    use wem_core::agent::provider::llm_client::LlmClient;
    use wem_core::agent::provider::Provider;
    use wem_core::agent::runtime::AgentRuntime;
    use wem_core::agent::session::SessionManager;
    use wem_core::agent::tools::ToolRegistry;
    use wem_core::knowledge::storage::SqliteStore;
    use wem_core::repo::init_memory_db;

    async fn test_app() -> App {
        let db = init_memory_db();
        let store = Arc::new(SqliteStore::new(db.clone()));
        let provider: Arc<dyn Provider> = Arc::new(LlmClient::new(
            "k".into(),
            "http://localhost".into(),
            "test".into(),
            1000,
            &HashMap::new(),
            None,
        ));
        let info = wem_core::agent::provider::provider_info::ProviderInfo {
            id: "test".into(),
            name: "test".into(),
            base_url: "http://localhost".into(),
            wire: wem_core::agent::provider::provider_info::WireApi::Chat,
            api_key: None,
            env_key: None,
            thinking_field: None,
            http_headers: HashMap::new(),
            env_http_headers: HashMap::new(),
            models: vec!["test".into()],
        };
        let registry = wem_core::agent::model_registry::ModelRegistry::from_providers(
            vec![(provider, info)],
            "test".into(),
        );
        let runtime = Arc::new(AgentRuntime::new(
            Arc::new(SessionManager::with_db(db.clone())),
            registry,
            Arc::new(ToolRegistry::new()),
            200_000,
            Some(db),
            HookEngine::new(vec![]),
        ));
        App::new(runtime, "test".into(), store).await
    }

    #[test]
    fn tool_summary_semantics() {
        // file_read → 行数；file_edit → diff 统计；其他 → 首行截短
        assert_eq!(tool_summary("file_read", "  1\thello\n  2\tworld\n"), "读取 2 行");
        assert_eq!(
            tool_summary("file_edit", "Replaced 1 occurrence(s) in a.md:\n+1 −1\n@@ -1,2 +1,2 @@"),
            "+1 −1"
        );
        assert_eq!(tool_summary("grep", "a.md:1: x\na.md:2: y"), "2 个匹配");
        assert_eq!(tool_summary("grep", "No matches."), "无匹配");
        assert_eq!(tool_summary("shell_exec", "hello"), "hello");
    }

    #[tokio::test]
    async fn render_fills_tool_click_rows() {
        let mut app = test_app().await;
        app.entries.push(ChatEntry::ToolCard {
            id: "t1".into(),
            name: "file_read".into(),
            args_summary: "a.md".into(),
            status: ToolCallStatus::Done,
            result: Some("  1\thello\n".into()),
        });
        let backend = ratatui::backend::TestBackend::new(80, 30);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|f| render_in_area(f, &mut app, Rect::new(0, 0, 80, 24)))
            .unwrap();
        assert!(!app.tool_click_rows.is_empty(), "真实渲染应填充 tool_click_rows");
        // 渲染后点击第一行 → 应展开
        let (row, idx) = app.tool_click_rows[0];
        assert!(!app.tool_expanded.contains(&idx), "初始应折叠");
        app.handle_tool_click(row);
        assert!(app.tool_expanded.contains(&idx), "真实渲染后点击应展开");
    }

    #[tokio::test]
    async fn thinking_fold_directly_followed_by_text() {
        let mut app = test_app().await;
        // thinking + 正文（默认折叠 thinking）
        app.entries.push(ChatEntry::AssistantText {
            text: "16 章核验结果。".into(),
            thinking: Some("16 章核验结果：\n结论一\n结论二".into()),
            parsed: std::cell::OnceCell::new(),
        });
        let (logical, _, _, _) = build_logical_lines(&app, 80);
        // thinking 折叠行后应**直接**是正文（无空行）；正文后 1 空行
        let rows: Vec<String> = logical.iter().map(|l| l.to_string()).collect();
        let thinking_idx = rows.iter().position(|r| r.contains("∴")).expect("应有 thinking 折叠行");
        let text_idx = rows.iter().position(|r| r.contains("16 章核验结果。")).expect("应有正文");
        assert_eq!(thinking_idx + 1, text_idx, "thinking 折叠行后应直接是正文（无空行）");
    }

    #[tokio::test]
    async fn thinking_fold_leading_newline_in_text() {
        let mut app = test_app().await;
        // 正文源文本以换行开头（模型常在 thinking 后换行再写正文）→ 不应在 thinking 后产生空行
        app.entries.push(ChatEntry::AssistantText {
            text: "\n16 章核验结果。".into(),
            thinking: Some("16 章核验结果：\n结论一".into()),
            parsed: std::cell::OnceCell::new(),
        });
        let (logical, _, _, _) = build_logical_lines(&app, 80);
        let rows: Vec<String> = logical.iter().map(|l| l.to_string()).collect();
        eprintln!("ROWS2: {rows:?}");
        let thinking_idx = rows.iter().position(|r| r.contains("∴")).expect("应有 thinking 折叠行");
        let text_idx = rows.iter().position(|r| r.contains("16 章核验结果。")).expect("应有正文");
        assert_eq!(thinking_idx + 1, text_idx, "正文前导换行不应在 thinking 后产生空行: {rows:?}");
    }

    #[tokio::test]
    async fn tool_fold_click_hits_title_and_summary() {
        let mut app = test_app().await;
        // 一个带结果的 ToolCard（默认折叠）
        app.entries.push(ChatEntry::ToolCard {
            id: "t1".into(),
            name: "file_read".into(),
            args_summary: "a.md".into(),
            status: ToolCallStatus::Done,
            result: Some("  1\thello\n  2\tworld\n".into()),
        });
        let (logical, _, tool_targets, _) = build_logical_lines(&app, 80);
        // 标题行 + 折叠摘要行都应登记为点击目标，且同一 entry
        assert_eq!(tool_targets.len(), 2, "标题行 + 摘要行都应可点击: {tool_targets:?}");
        assert_eq!(tool_targets[0].1, 0);
        assert_eq!(tool_targets[1].1, 0);

        // 模拟 render_in_area 的 tool_click_rows 填充（scroll=0, chat_area 顶部）
        let (_visual, line_offsets) = layout::wrap_lines_with_offsets(&logical, 80);
        app.chat_area = Rect::new(0, 0, 80, 24);
        app.tool_click_rows.clear();
        for (logical_idx, entry_idx) in &tool_targets {
            if let Some(&visual_row) = line_offsets.get(*logical_idx) {
                app.tool_click_rows.push((visual_row as u16, *entry_idx));
            }
        }
        assert_eq!(app.tool_click_rows.len(), 2, "两个可点行都应映射到终端行");

        // 默认折叠
        assert!(!app.tool_expanded.contains(&0));

        // 点摘要行（▲ ⎿ ...）→ 展开
        let (summary_row, _) = app.tool_click_rows[1];
        app.handle_tool_click(summary_row);
        assert!(app.tool_expanded.contains(&0), "点摘要行应展开");

        // 点标题行（● file_read...）→ 收起
        let (title_row, _) = app.tool_click_rows[0];
        app.handle_tool_click(title_row);
        assert!(!app.tool_expanded.contains(&0), "点标题行应收起");
    }

    /// 回归测试：内容超出可视区（scroll > 0）时，折叠行点击目标必须正确映射到终端行。
    /// 旧代码误将 line_offsets 的绝对视觉行索引又加了 scroll，导致贴底滚动时
    /// 底部条目的点击行要么不记录、要么映射到屏幕外——"点了不展开"。
    #[tokio::test]
    async fn tool_fold_click_works_when_scrolled() {
        let mut app = test_app().await;
        // 撑高滚动区：30 条用户消息（每条 ~2 视觉行），总行数远超可视高度
        for i in 0..30 {
            app.entries.push(ChatEntry::UserMessage {
                text: format!("消息 {i}：填充内容用于撑高滚动区"),
            });
        }
        let tool_entry_idx = app.entries.len();
        // 最后一条是带结果的工具卡片（默认折叠）
        app.entries.push(ChatEntry::ToolCard {
            id: "t1".into(),
            name: "file_read".into(),
            args_summary: "a.md".into(),
            status: ToolCallStatus::Done,
            result: Some("  1\thello\n".into()),
        });

        // 小窗口（高度 10）渲染 → auto_scroll 贴底，tool card 在可视区底部附近
        let backend = ratatui::backend::TestBackend::new(80, 12);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|f| render_in_area(f, &mut app, Rect::new(0, 0, 80, 10)))
            .unwrap();

        // 前提：内容确实超出可视区，scroll > 0
        assert!(app.scroll_offset > 0, "内容超出可视区，scroll 应 > 0（实际 {}）", app.scroll_offset);

        // tool_click_rows 应非空——旧 bug 在 scroll > 0 时对底部条目返回空
        assert!(
            !app.tool_click_rows.is_empty(),
            "滚动后 tool_click_rows 不应为空（旧 bug：贴底时底部条目不记录点击目标）"
        );
        // 所有点击行必须在 chat_area [0, 10) 内，且指向最后的 tool entry
        for (row, idx) in &app.tool_click_rows {
            assert_eq!(*idx, tool_entry_idx, "点击目标应指向最后的 tool entry");
            assert!(*row < 10, "终端行 {row} 应在 chat_area (0..10) 内");
        }

        // 点击应能 toggle 展开
        let (click_row, _) = app.tool_click_rows[0];
        assert!(!app.tool_expanded.contains(&tool_entry_idx), "初始应折叠");
        app.handle_tool_click(click_row);
        assert!(
            app.tool_expanded.contains(&tool_entry_idx),
            "滚动状态下点击应展开（旧 bug：行不匹配导致无反应）"
        );
    }

    /// 完整事件流测试：模拟真实 Down → Up 鼠标事件，验证 handle_mouse_event
    /// 的 is_click 判定 → handle_tool_click → toggle 全链路（scroll = 0）。
    #[tokio::test]
    async fn mouse_event_flow_toggles_fold() {
        let mut app = test_app().await;
        app.entries.push(ChatEntry::ToolCard {
            id: "t1".into(),
            name: "file_read".into(),
            args_summary: "a.md".into(),
            status: ToolCallStatus::Done,
            result: Some("  1\thello\n".into()),
        });
        let backend = ratatui::backend::TestBackend::new(80, 30);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|f| render_in_area(f, &mut app, Rect::new(0, 0, 80, 24)))
            .unwrap();

        assert!(!app.tool_click_rows.is_empty());
        let (click_row, idx) = app.tool_click_rows[0];
        assert!(!app.tool_expanded.contains(&idx), "初始应折叠");

        // 模拟 Down → Up（同位置 = 单击）
        crate::tui::handle_mouse_event(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 5,
                row: click_row,
                modifiers: KeyModifiers::empty(),
            },
        );
        crate::tui::handle_mouse_event(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: 5,
                row: click_row,
                modifiers: KeyModifiers::empty(),
            },
        );
        assert!(app.tool_expanded.contains(&idx), "Down→Up 事件流应 toggle 展开");
    }

    /// 完整事件流 + scroll > 0：坐标修复后，贴底滚动状态下 Down→Up 应正确 toggle。
    #[tokio::test]
    async fn mouse_event_flow_toggles_fold_when_scrolled() {
        let mut app = test_app().await;
        for i in 0..30 {
            app.entries.push(ChatEntry::UserMessage {
                text: format!("消息 {i}：填充内容用于撑高滚动区"),
            });
        }
        let tool_idx = app.entries.len();
        app.entries.push(ChatEntry::ToolCard {
            id: "t1".into(),
            name: "file_read".into(),
            args_summary: "a.md".into(),
            status: ToolCallStatus::Done,
            result: Some("  1\thello\n".into()),
        });
        let backend = ratatui::backend::TestBackend::new(80, 12);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|f| render_in_area(f, &mut app, Rect::new(0, 0, 80, 10)))
            .unwrap();
        assert!(app.scroll_offset > 0, "应处于滚动状态");
        assert!(!app.tool_click_rows.is_empty());

        let (click_row, _) = app.tool_click_rows[0];
        crate::tui::handle_mouse_event(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 5,
                row: click_row,
                modifiers: KeyModifiers::empty(),
            },
        );
        crate::tui::handle_mouse_event(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: 5,
                row: click_row,
                modifiers: KeyModifiers::empty(),
            },
        );
        assert!(
            app.tool_expanded.contains(&tool_idx),
            "scroll>0 时 Down→Up 应 toggle 展开"
        );
    }

    /// Jump to bottom 按钮：向上滚动后点击应恢复 auto_scroll。
    #[tokio::test]
    async fn jump_to_bottom_button_click() {
        let mut app = test_app().await;
        for i in 0..30 {
            app.entries.push(ChatEntry::UserMessage {
                text: format!("消息 {i}"),
            });
        }
        let backend = ratatui::backend::TestBackend::new(80, 12);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        // 先贴底渲染
        terminal
            .draw(|f| render_in_area(f, &mut app, Rect::new(0, 0, 80, 10)))
            .unwrap();
        // 向上滚动脱离最新
        app.auto_scroll = false;
        app.scroll_offset = 0;
        terminal
            .draw(|f| render_in_area(f, &mut app, Rect::new(0, 0, 80, 10)))
            .unwrap();

        let btn = app.jump_to_bottom_btn.expect("应有 Jump to bottom 按钮");
        crate::tui::handle_mouse_event(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: btn.x + 1,
                row: btn.y,
                modifiers: KeyModifiers::empty(),
            },
        );
        crate::tui::handle_mouse_event(
            &mut app,
            MouseEvent {
                kind: MouseEventKind::Up(MouseButton::Left),
                column: btn.x + 1,
                row: btn.y,
                modifiers: KeyModifiers::empty(),
            },
        );
        assert!(app.auto_scroll, "点击 Jump to bottom 应恢复 auto_scroll");
    }
}
