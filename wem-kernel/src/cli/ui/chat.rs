//! 聊天区渲染 —— 对话条目、流式文本、工具卡片
//!
//! 渲染流程（方向 2/3 合并方案）：
//! 1. `build_logical_lines` 把 entries/streaming 转成带样式的逻辑行（保留各 entry 样式逻辑）
//! 2. `layout::wrap_lines` 按终端宽度 wrap 成视觉行 —— 解决 Paragraph::wrap 拿不到真实行数的问题
//! 3. 按 scroll 取 `[scroll, scroll+visible)` 虚拟窗口渲染（长对话只绘制可见行）
//! 4. 边缘 ▲/▼ 指示上方/下方仍有未显示内容（对标 Claude Code）
//!
//! 配色统一走 `theme`（对标 Claude Code 语义化真彩色）。

use ratatui::{
    Frame,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph},
};
use ratatui::layout::Rect;

use crate::cli::app::{App, ChatEntry, ToolCallStatus, spinner_char};
use super::{layout, markdown, theme};

pub fn render_in_area(f: &mut Frame, app: &mut App, chat_area: Rect) {
    // 记录聊天区矩形，供鼠标选区坐标映射（终端 cell → 绝对视觉行）
    app.chat_area = chat_area;
    let width = chat_area.width.max(1) as usize;
    let visible = chat_area.height.max(1) as usize;

    // ① 逻辑行 → ② 视觉行（按宽度 wrap，得到精确总行数）
    let logical = build_logical_lines(app);
    let visual = layout::wrap_lines(&logical, width);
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

/// 构建逻辑行（entry → 带 styled span 的 Line，未 wrap）。
/// 各 entry 的样式逻辑集中在此，wrap 由 layout 模块统一处理。
fn build_logical_lines(app: &App) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();

    for entry in &app.entries {
        match entry {
            ChatEntry::UserMessage { text } => {
                lines.push(Line::from(vec![
                    Span::styled("❯ ", Style::default().fg(theme::SUCCESS).add_modifier(Modifier::BOLD)),
                ]));
                for line in text.lines() {
                    lines.push(Line::from(Span::styled(format!("  {}", line), Style::default().fg(theme::TEXT))));
                }
                lines.push(Line::raw(""));
            }
            ChatEntry::AssistantText { text } => {
                let mut md = markdown::render_lines(text);
                // 助手消息首行加 ⏺ 标记（对标 Claude Code BLACK_CIRCLE）
                if let Some(first) = md.first_mut() {
                    let mut spans = std::mem::take(&mut first.spans);
                    let mut prefix = vec![Span::styled(
                        "⏺ ",
                        Style::default().fg(theme::ACCENT).add_modifier(Modifier::BOLD),
                    )];
                    prefix.append(&mut spans);
                    first.spans = prefix;
                }
                lines.extend(md);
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
                let (icon, fg) = match status {
                    ToolCallStatus::Running => (spinner_char(app.tick_frame), theme::WARNING),
                    ToolCallStatus::Done => ("✓", theme::SUCCESS),
                    ToolCallStatus::Error => ("✗", theme::ERROR),
                };
                // ⏺ 前缀（对标 Claude Code ToolUseLoader）+ 状态 icon + 工具名 + 参数摘要
                lines.push(Line::from(vec![
                    Span::styled("  ⏺ ", Style::default().fg(theme::ACCENT).add_modifier(Modifier::BOLD)),
                    Span::styled(format!("{} ", icon), Style::default().fg(fg).add_modifier(Modifier::BOLD)),
                    Span::styled(format!("{}", name), Style::default().fg(fg).add_modifier(Modifier::BOLD)),
                    Span::styled(format!(" {}", truncate_str(args_summary, 80)), Style::default().fg(theme::SUBTLE)),
                ]));
                // 结果默认折叠：只显示前 3 行（对标 Claude Code 默认折叠，点击展开后续）
                if let Some(res) = result {
                    let res_style = match status {
                        ToolCallStatus::Error => Style::default().fg(theme::ERROR),
                        _ => Style::default().fg(theme::SUBTLE),
                    };
                    for res_line in truncate_str(res, 200).lines().take(3) {
                        lines.push(Line::from(vec![
                            Span::styled("    ", Style::default()),
                            Span::styled(res_line.to_string(), res_style),
                        ]));
                    }
                }
            }
        }
    }

    // 流式响应（带光标块）
    if !app.streaming_text.is_empty() {
        for line in markdown::render_lines(&app.streaming_text) { lines.push(line); }
        lines.push(Line::from(Span::styled(" ▍", Style::default().fg(theme::ACCENT))));
    }

    // 空状态占位
    if app.entries.is_empty() && app.streaming_text.is_empty() {
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled("  wem agent", Style::default().fg(theme::ACCENT).add_modifier(Modifier::BOLD))));
        lines.push(Line::from(Span::styled(
            "  Type a message or /help for commands.\n  Shift+Enter for multi-line input.",
            Style::default().fg(theme::SUBTLE),
        )));
    }

    lines
}

fn truncate_str(s: &str, max: usize) -> String {
    if s.len() > max {
        format!("{}...", &s[..s.floor_char_boundary(max)])
    } else {
        s.to_string()
    }
}
