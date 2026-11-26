//! 对话条目渲染：用户消息 / 助手（思考 + markdown）/ 子 agent 卡 / 空对话欢迎卡。

use std::sync::Arc;

use ratatui::layout::Rect;
use ratatui::{
    Frame,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Padding, Paragraph},
};

use super::view::LineTarget;
use crate::app::{App, ChatEntry, ChatState, ThinkingKey};
use crate::ui::base::text;
use crate::ui::base::theme;
use crate::ui::chat::streaming;
use crate::ui::markdown;

// ─── 空对话欢迎卡（新会话首屏引导）────────────────────────────

/// 欢迎卡回答三个问题：我在哪（目录/模型）、能干嘛（直接说话 + 命令 +
/// 知识库）、怎么开始（示例提问）。学 CodeWhale 的居中面板范式（边框 +
/// 标题 + 内衬留白）。纯空状态视图——不进消息流，第一条消息发出即被
/// 真实对话替代。
pub(super) fn render_welcome(f: &mut Frame, app: &App, area: Rect) {
    if area.width < 24 || area.height < 3 {
        return;
    }
    let accent = Style::default()
        .fg(theme::accent())
        .add_modifier(Modifier::BOLD);
    let text = Style::default().fg(theme::text());
    let subtle = Style::default().fg(theme::subtle());
    let key = Style::default()
        .fg(theme::accent())
        .add_modifier(Modifier::BOLD);

    // 窄 / 矮终端：两行要点即可。此前 <12 行直接不画，60x14 的终端首屏
    // 是一片空白，新用户看不到任何引导
    if area.height < 12 || area.width < 44 {
        let lines = vec![
            Line::from(Span::styled("欢迎使用 Wem — 终端里的 AI 工作台", accent)),
            Line::from(Span::styled(
                "直接输入对话即可开始；/ 查看命令，Tab 进知识库",
                subtle,
            )),
        ];
        f.render_widget(Paragraph::new(lines), area);
        return;
    }

    // 面板宽度定下后再排版内容：路径按剩余列宽中间省略（此前整串硬塞，
    // 40 列的终端上目录名被右边框盖掉——最该看见的末段反而看不见）
    let panel_w = 52.min(area.width.saturating_sub(4));
    let content_w = (panel_w as usize).saturating_sub(6); // 去左右内衬
    let dir = text::truncate_path(
        &app.env.working_dir.to_string_lossy(),
        content_w.saturating_sub(8), // 减 "  目录  " 标签
    );

    let mut lines = vec![
        Line::from(Span::styled("欢迎使用 Wem", accent)),
        Line::from(Span::styled("终端里的 AI 工作台", subtle)),
        Line::raw(""),
        Line::from(vec![
            Span::styled("  目录  ", subtle),
            Span::styled(dir, text),
        ]),
        Line::from(vec![
            Span::styled("  模型  ", subtle),
            Span::styled(app.env.model.clone(), text),
        ]),
        Line::raw(""),
        Line::from(Span::styled("直接输入对话即可开始，比如：", text)),
        Line::from(Span::styled("  解释这个文件夹的结构", subtle)),
        Line::from(Span::styled("  帮我找到失败的测试并修复", subtle)),
        Line::raw(""),
    ];
    // 键位行按内容宽度取舍：窄面板上只留最常用的两条
    if content_w >= 40 {
        lines.push(Line::from(vec![
            Span::styled("/help", key),
            Span::styled(" 命令   ", subtle),
            Span::styled("Tab", key),
            Span::styled(" 知识库   ", subtle),
            Span::styled("/config", key),
            Span::styled(" 模型配置", subtle),
        ]));
    } else {
        lines.push(Line::from(vec![
            Span::styled("/help", key),
            Span::styled(" 命令   ", subtle),
            Span::styled("Tab", key),
            Span::styled(" 知识库", subtle),
        ]));
    }

    // 居中面板（宽高不够时缩到可用工作空间），垂直位置居中偏上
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
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(Style::default().fg(theme::inactive()))
        .padding(Padding::new(3, 3, 1, 1));
    f.render_widget(Paragraph::new(lines).block(block), panel);
}

/// 用户消息：❯ 提示符 + 首行文本同行、续行缩进 2，整块暗背景铺满整行
/// （只盖文本长度会显成一条短色块，不成「块」）。首行登记为吸附 pin 目标。
pub(super) fn push_user_message(
    lines: &mut Vec<Line<'static>>,
    user_targets: &mut Vec<LineTarget>,
    idx: usize,
    text: &str,
    width: usize,
) {
    user_targets.push((lines.len(), idx));
    let prompt_style = Style::default()
        .fg(theme::success())
        .add_modifier(Modifier::BOLD)
        .bg(theme::user_msg_bg());
    let text_style = Style::default().fg(theme::text()).bg(theme::user_msg_bg());
    let mut first = true;
    for line in text.lines() {
        let mut l = if first {
            first = false;
            Line::from(vec![
                Span::styled("❯ ", prompt_style),
                Span::styled(line.to_string(), text_style),
            ])
        } else {
            Line::from(Span::styled(format!("  {}", line), text_style))
        };
        text::fill_bg(&mut l, width, theme::user_msg_bg());
        lines.push(l);
    }
    if first {
        // 空消息：仅 ❯
        lines.push(Line::from(vec![Span::styled("❯ ", prompt_style)]));
    }
}

/// 助手消息：已完成 thinking（默认折叠摘要，点击展开）+ markdown 正文（● gutter）。
#[allow(clippy::too_many_arguments)]
pub(super) fn push_assistant(
    lines: &mut Vec<Line<'static>>,
    thinking_targets: &mut Vec<LineTarget>,
    chat: &ChatState,
    idx: usize,
    text: &str,
    thinking: Option<&str>,
    parsed: &std::cell::OnceCell<Arc<markdown::ParsedMarkdown>>,
    width: usize,
) {
    if let Some(t) = thinking.filter(|t| !t.is_empty()) {
        let expanded = chat.thinking_open(ThinkingKey::Entry(idx));
        // 标题行始终可点击：折叠时是摘要行，展开时是 "思考（N行）▾" 标题行
        thinking_targets.push((lines.len(), idx));
        // 形态与流式思考共用（streaming::expanded/collapsed）：落定瞬间不跳变
        if expanded {
            lines.extend(streaming::expanded_thinking(t));
            lines.push(Line::raw(""));
        } else {
            lines.push(streaming::collapsed_thinking(t, width));
        }
    }
    // 延迟解析 + 缓存：首次解析走 pulldown-cmark + syntect，后续只走 render
    let parsed_md = parsed.get_or_init(|| Arc::new(markdown::parse(text)));
    // 排版宽与流式正文同一个口径（聊天区宽 - gutter）：比它宽一列，整行就会被
    // 兜底折行从中间劈开
    let mut md = markdown::render_parsed(parsed_md, streaming::body_width(width));
    // 去掉正文前导空行：模型常在 thinking 后换行再写正文（text 以 \n 开头），
    // markdown 会渲染出前导空行，造成 thinking 折叠行与正文之间多出空隙
    while md
        .first()
        .is_some_and(|l| l.spans.iter().all(|s| s.content.is_empty()))
    {
        md.remove(0);
    }
    streaming::apply_gutter(&mut md, true);
    lines.extend(md);
}

/// 子 agent 卡：树形两行（对标 Claude Code 的 AgentProgressLine）——运行中
/// ├─ 标题 + 计数；落定 └─ 标题 + 结果与历时。标题吃扣除尾标后的剩余宽度，
/// 首行永远单行——长任务文本不再把卡撑爆
pub(super) fn push_sub_agent(lines: &mut Vec<Line<'static>>, entry: &ChatEntry, width: usize) {
    use unicode_width::UnicodeWidthStr;

    let ChatEntry::SubAgentCard {
        title,
        done,
        failed,
        tool_count,
        last_action,
        started,
        ..
    } = entry
    else {
        return;
    };
    let (tail, tail_color) = if *done {
        if *failed {
            (format!(" · 失败（{tool_count} 次工具）"), theme::error())
        } else {
            // 子 agent 一轮跑完回待机（可再派活）——不是永久完成
            (
                format!(
                    " · 本轮完成 · 待机（{tool_count} 次工具 · {}）",
                    text::fmt_elapsed(started.elapsed())
                ),
                theme::inactive(),
            )
        }
    } else if *tool_count > 0 {
        (format!(" · {tool_count} 次工具"), theme::inactive())
    } else {
        (String::new(), theme::inactive())
    };
    let tree = if *done { "  └─ " } else { "  ├─ " };
    // 树前缀 5 列 + 徽标 3 列；标题拿扣除尾标后的剩余宽度
    let budget = width.saturating_sub(8 + tail.width());
    lines.push(Line::from(vec![
        Span::styled(tree, Style::default().fg(theme::subtle())),
        Span::styled("🧩 ", Style::default()),
        Span::styled(
            text::truncate_width(title, budget),
            Style::default()
                .fg(theme::text())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(tail, Style::default().fg(tail_color)),
    ]));
    if !*done && !last_action.is_empty() {
        // 「  │  ⎿  」占 7 列：最近动作按剩余宽截断。写死一个 100 列额度的话，
        // 窄终端上这行会越过聊天区、被兜底折行从严里劈开
        lines.push(Line::from(vec![
            Span::styled("  │  ⎿  ", Style::default().fg(theme::subtle())),
            Span::styled(
                text::truncate_width(last_action, width.saturating_sub(7)),
                Style::default().fg(theme::subtle()),
            ),
        ]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::super::view::{LogicalLines, build_entries_lines, render_in_area};
    use crate::test_support::test_app;

    /// 把缓冲区整屏取成文本（换行分段）：断言渲染结果用
    fn buffer_text(buf: &ratatui::buffer::Buffer) -> String {
        let area = buf.area;
        (0..area.height)
            .map(|y| {
                (0..area.width)
                    .map(|x| buf[(area.x + x, area.y + y)].symbol())
                    // 宽字符的续格是空符号：跳过，否则中文会被拆成「欢 迎」
                    .filter(|sym| !sym.is_empty())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join(
                "
",
            )
    }

    /// 欢迎卡在窄 / 矮终端上也要给得出引导：此前 <12 行整卡不画（60x14 的
    /// 终端首屏空白），40 列的终端上目录名被右边框盖掉
    #[tokio::test]
    async fn welcome_card_survives_small_terminals() {
        let mut app = test_app().await;
        // 矮：降级成两行要点
        let backend = ratatui::backend::TestBackend::new(60, 14);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|f| render_in_area(f, &mut app, Rect::new(0, 0, 60, 8)))
            .unwrap();
        // 宽字符在缓冲区里占两格（续格是空符号/空格），比较前先去掉空白
        let squeeze = |t: &str| t.chars().filter(|c| !c.is_whitespace()).collect::<String>();
        let text = squeeze(&buffer_text(terminal.backend().buffer()));
        assert!(
            text.contains("欢迎使用Wem"),
            "矮终端也要有引导:
{text}"
        );

        // 窄：目录行在，且长路径以中间省略呈现（末段不被右边框吃掉）
        let backend = ratatui::backend::TestBackend::new(44, 30);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|f| render_in_area(f, &mut app, Rect::new(0, 0, 44, 24)))
            .unwrap();
        let text = squeeze(&buffer_text(terminal.backend().buffer()));
        assert!(
            text.contains("目录"),
            "窄终端要有目录行:
{text}"
        );
        assert!(
            text.contains('…'),
            "长路径应中间省略:
{text}"
        );
    }

    #[tokio::test]
    async fn thinking_fold_directly_followed_by_text() {
        let mut app = test_app().await;
        app.main.chat.push_entry(ChatEntry::AssistantText {
            text: "16 章核验结果。".into(),
            thinking: Some("16 章核验结果：\n结论一\n结论二".into()),
            parsed: std::cell::OnceCell::new(),
        });
        let LogicalLines { lines: logical, .. } =
            build_entries_lines(&app.main.chat, app.tick_frame, 80);
        let rows: Vec<String> = logical.iter().map(|l| l.to_string()).collect();
        let thinking_idx = rows
            .iter()
            .position(|r| r.contains("∴"))
            .expect("应有 thinking 折叠行");
        let text_idx = rows
            .iter()
            .position(|r| r.contains("16 章核验结果。"))
            .expect("应有正文");
        assert_eq!(
            thinking_idx + 1,
            text_idx,
            "thinking 折叠行后应直接是正文（无空行）"
        );
    }
}
