//! 聊天区渲染 —— 对话条目、流式文本、工具卡片
//!
//! 渲染流程（方向 2/3 合并方案）：
//! 1. build_entries_lines / build_streaming_visual 把条目与流式段转成带样式的行
//! 2. layout::wrap_lines 按终端宽度 wrap 成视觉行 —— 解决 Paragraph::wrap 拿不到真实行数的问题
//! 3. 按 scroll 取 [scroll, scroll+visible) 虚拟窗口渲染（长对话只绘制可见行）
//! 4. 边缘 ▲/▼ 指示上方/下方仍有未显示内容；滚动脱离最新内容时，
//!    底部浮动 Jump to bottom 按钮 + 顶部吸附最近用户消息（对标 Claude Code）
//!
//! 配色统一走 theme（对标 Claude Code 语义化真彩色）。

use std::sync::Arc;

use ratatui::layout::Rect;
use ratatui::{
    Frame,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Padding, Paragraph},
};
use unicode_width::UnicodeWidthStr;

use super::{layout, markdown, theme};
use crate::app::chat::is_edit_tool;
use crate::app::visual_cache::VisualKey;
use crate::app::{App, ChatEntry, ChatState, ChatView, ThinkingKey, ToolCallStatus};

pub fn render_in_area(f: &mut Frame, app: &mut App, chat_area: Rect) {
    // 空对话的欢迎卡（新会话首屏引导；不进消息流，第一条消息发出即消失。
    // 恢复的会话有历史消息，不走这里）
    if !app.main.chat.has_content() {
        render_welcome(f, app, chat_area);
        return;
    }
    render_view(f, &mut app.main, app.tick_frame, chat_area);
}

/// 对话视图渲染管线（主对话与子 agent 观察视图共用同一套）：
/// entries 布局缓存 → streaming 增量 → 虚拟窗口 + 滚动 / 吸附 pin / 跳底按钮
pub fn render_view(f: &mut Frame, view: &mut ChatView, tick: u32, chat_area: Rect) {
    let ChatView { chat, scroll } = view;
    scroll.chat_area = chat_area;
    let width = chat_area.width.max(1) as usize;
    let visible = chat_area.height.max(1) as usize;

    // ── ① entries 部分：布局缓存 ──
    // 键 = 内容版本号（任何写入都 bump）+ 终端宽度 + 主题名；有工具卡执行中时
    // 再加秒级时间戳（耗时文本一秒一变）。spinner 字形不进键——它由下面的
    // 按帧补丁负责。滚动、空闲、纯打字时键恒定：零 build 零 wrap。这是长对话
    // 下输入延迟与滚动卡顿的结构性根治——原来每次按键/滚动都全量重建几千行
    // 重算交给 ChatState（脏了才扫一遍 entries）：渲染层不该知道这个缓存
    // 怎么维护，写入点也只该有一个
    chat.refresh_running_tools();
    let has_running = chat.tools_running;
    let key = VisualKey {
        version: chat.version,
        width,
        theme: theme::current_name_static(),
        animating: has_running,
        // 秒级：卡上耗时一秒一变；spinner 字形由下面的补丁负责，不进键
        secs: if has_running { secs_now() } else { 0 },
    };
    if !chat.layout.cache.matches(&key) {
        let built = build_entries_lines(chat, tick, width);
        let (visual, offsets) = layout::wrap_lines_with_offsets(&built.lines, width);
        chat.layout.cache.set(key, visual, offsets);
        chat.layout.thinking_targets = built.thinking_targets;
        chat.layout.tool_targets = built.tool_targets;
        chat.layout.user_targets = built.user_targets;
        chat.layout.spinner_rows = built.spinner_rows;
    }

    // ── ② streaming 部分：思考段 + 正文尾部每帧现算，正文稳定前缀走缓存 ──
    let (stream_head, stream_tail) = build_streaming_visual(chat, width);
    let entries_visual_len = chat.layout.cache.len();
    let prefix_visual: &[Line] = chat
        .streaming_cache
        .as_ref()
        .map(|c| c.visual.as_slice())
        .unwrap_or(&[]);
    let total = entries_visual_len + stream_head.len() + prefix_visual.len() + stream_tail.len();

    // ③ 滚动偏移：auto_scroll 贴底；手动滚动 clamp 到 [0, max_scroll]
    let max_scroll = total.saturating_sub(visible);
    // 到底恢复跟随（对标 Claude Code：滚回底部即重新粘最新）
    if !scroll.auto_follow && max_scroll > 0 && scroll.offset >= max_scroll {
        scroll.auto_follow = true;
    }
    let offset = if scroll.auto_follow {
        max_scroll
    } else {
        scroll.offset.min(max_scroll)
    };
    scroll.offset = offset; // 同步 clamp，避免越界

    // 记录本帧 thinking 折叠行在终端的位置（供鼠标点击命中）。仅记录可见行。
    // visual_row 来自缓存 offsets，是内容绝对视觉行索引（0 = 内容顶部）；
    // 可见窗口为 [offset, offset+visible)，映射到终端行 chat_area.y + (visual_row − offset)。
    let cache = &chat.layout;
    chat.thinking_click_rows.clear();
    for (logical_idx, entry_idx) in &cache.thinking_targets {
        if let Some(&visual_row) = cache.cache.offsets().get(*logical_idx)
            && visual_row >= offset
            && visual_row < offset + visible
        {
            let term_row = chat_area.y + (visual_row - offset) as u16;
            chat.thinking_click_rows
                .push((term_row, ThinkingKey::Entry(*entry_idx)));
        }
    }
    // 流式 thinking 折叠行（生成中）：它的首行就是 stream_head 的第 0 行，
    // 视觉行号 = entries 视觉行数。登记为点击目标——展开/收起与已完成条目
    // 同构（同一个槽位，规则只有一处）
    if !chat.streaming_thinking.is_empty() {
        let vr = entries_visual_len;
        if vr >= offset && vr < offset + visible {
            chat.thinking_click_rows
                .push((chat_area.y + (vr - offset) as u16, ThinkingKey::Streaming));
        }
    }
    // 工具调用折叠行同理（标题行可点击 toggle）
    chat.tool_click_rows.clear();
    for (logical_idx, entry_idx) in &cache.tool_targets {
        if let Some(&visual_row) = cache.cache.offsets().get(*logical_idx)
            && visual_row >= offset
            && visual_row < offset + visible
        {
            let term_row = chat_area.y + (visual_row - offset) as u16;
            chat.tool_click_rows.push((term_row, *entry_idx));
        }
    }

    // 虚拟窗口：四段各取可见部分（只 clone 可见的几十行——前缀整段不进内存）
    let shown = collect_window(
        &[
            cache.cache.visual(),
            &stream_head,
            prefix_visual,
            &stream_tail,
        ],
        offset,
        visible,
    );
    let para = Paragraph::new(shown).block(Block::default());
    f.render_widget(para, chat_area);

    // spinner 字形按帧补丁：缓存里存的是构建那一帧的字形，这里用当前帧覆盖
    // 这些格子的字符（样式不动）。等于把「每帧都变的那一个字符」从缓存键里
    // 摘出来——运行中的工具卡不再让整份 entries 每帧重建
    if has_running && !cache.spinner_rows.is_empty() {
        let glyph = super::text::spinner_char(tick);
        let buf = f.buffer_mut();
        for &li in &cache.spinner_rows {
            let Some(&vr) = cache.cache.offsets().get(li) else {
                continue;
            };
            if vr < offset || vr >= offset + visible {
                continue;
            }
            let y = chat_area.y + (vr - offset) as u16;
            if let Some(cell) = buf.cell_mut((chat_area.x, y)) {
                cell.set_symbol(glyph);
            }
        }
    }

    // 最近输入动态吸附顶部：找到可视窗口下方第一条用户消息，随滚动更新。
    // 向上浏览历史时，pin 始终显示"紧接着窗口下方的用户提问"，提供上下文锚点；
    // 滚到底部（该消息进入可视区）时 pin 自动消失（对标 Claude Code）。
    // 找到最后一条 visual_row < scroll+visible 的用户消息——即当前可视内容
    // 对应的提问。若该提问本身已在可视区内（>= scroll）则不显示 pin。
    let pin_msg: Option<&str> = cache
        .user_targets
        .iter()
        .filter_map(|(li, ei)| {
            let vr = cache.cache.offsets().get(*li).copied()?;
            if vr < offset + visible {
                Some((vr, *ei))
            } else {
                None
            }
        })
        .max_by_key(|(vr, _)| *vr)
        .and_then(|(vr, ei)| {
            if vr >= offset {
                return None;
            }
            match &chat.entries[ei] {
                ChatEntry::UserMessage { text } => Some(text.as_str()),
                _ => None,
            }
        });
    if let Some(msg) = pin_msg {
        let pin_y = chat_area.y;
        let pin_w = chat_area.width;
        f.render_widget(
            Clear,
            Rect {
                x: chat_area.x,
                y: pin_y,
                width: pin_w,
                height: 1,
            },
        );
        let first_line = msg.lines().next().unwrap_or("");
        let prefix = "❯ ";
        let prefix_w = UnicodeWidthStr::width(prefix);
        let avail = (pin_w as usize).saturating_sub(prefix_w);
        let truncated = super::text::truncate_width(first_line, avail);
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    prefix,
                    Style::default()
                        .fg(theme::success())
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(truncated, Style::default().fg(theme::inactive())),
            ])),
            Rect {
                x: chat_area.x,
                y: pin_y,
                width: pin_w,
                height: 1,
            },
        );
    }

    // pin 覆盖了顶部行 → 清除该行的 click targets（避免点击穿透到隐藏的内容）
    if pin_msg.is_some() {
        let pin_y = chat_area.y;
        chat.thinking_click_rows.retain(|(r, _)| *r != pin_y);
        chat.tool_click_rows.retain(|(r, _)| *r != pin_y);
    }

    // Jump to bottom 按钮：底部居中浮动，点击跳回最新（对标 Claude Code）
    scroll.jump_to_bottom_btn = None;
    if !scroll.auto_follow && offset + visible < total {
        let btn_y = chat_area.y + chat_area.height.saturating_sub(1);
        let label = " ↓ Jump to bottom ";
        let label_w = UnicodeWidthStr::width(label) as u16;
        let btn_x = chat_area.x + (chat_area.width.saturating_sub(label_w)) / 2;
        let btn_rect = Rect {
            x: btn_x,
            y: btn_y,
            width: label_w,
            height: 1,
        };
        f.render_widget(Clear, btn_rect);
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                label,
                Style::default()
                    .fg(theme::on_accent())
                    .bg(theme::accent())
                    .add_modifier(Modifier::BOLD),
            ))),
            btn_rect,
        );
        scroll.jump_to_bottom_btn = Some(btn_rect);
    }
}

/// (logical_idx, entry_idx)：逻辑行号 → chat entry 的映射（点击定位用）
type LineTarget = (usize, usize);

/// 从多段视觉行里取 [offset, offset+visible) 窗口。分段是为了让 streaming 的
/// 稳定前缀留在缓存里——整段 clone 一遍只为取其中几十行是纯浪费
fn collect_window(
    segments: &[&[Line<'static>]],
    offset: usize,
    visible: usize,
) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::with_capacity(visible);
    let mut seg_start = 0usize;
    for seg in segments {
        if out.len() >= visible {
            break;
        }
        let seg_end = seg_start + seg.len();
        if seg_end > offset {
            let from = offset.saturating_sub(seg_start);
            let take = (visible - out.len()).min(seg.len().saturating_sub(from));
            out.extend(seg[from..from + take].iter().cloned());
        }
        seg_start = seg_end;
    }
    out
}

/// 进程启动以来的秒数（单调时钟）：布局缓存的秒级键用它——SystemTime 会
/// 被对时/夏令时拨动，Instant 不会
fn secs_now() -> u64 {
    static BASE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    BASE.get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs()
}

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
    /// 首列是 spinner 字形的逻辑行（执行中的工具卡 / 工具组头）：渲染时按帧
    /// 把当前字形补丁上去，字形因此不必进布局缓存键
    spinner_rows: Vec<usize>,
}

// ─── 空对话欢迎卡（新会话首屏引导）────────────────────────────

/// 欢迎卡回答三个问题：我在哪（目录/模型）、能干嘛（直接说话 + 命令 +
/// 知识库）、怎么开始（示例提问）。学 CodeWhale 的居中面板范式（边框 +
/// 标题 + 内衬留白）。纯空状态视图——不进消息流，第一条消息发出即被
/// 真实对话替代。
fn render_welcome(f: &mut Frame, app: &App, area: Rect) {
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
                "直接输入对话即可开始；/ 查看命令，⇥ 进知识库",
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
    let dir = super::text::truncate_path(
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
        Line::from(Span::styled("  解释这个项目的结构", subtle)),
        Line::from(Span::styled("  帮我找到失败的测试并修复", subtle)),
        Line::raw(""),
    ];
    // 键位行按内容宽度取舍：窄面板上只留最常用的两条
    if content_w >= 40 {
        lines.push(Line::from(vec![
            Span::styled("/help", key),
            Span::styled(" 命令   ", subtle),
            Span::styled("⇥", key),
            Span::styled(" 知识库   ", subtle),
            Span::styled("/config", key),
            Span::styled(" 模型配置", subtle),
        ]));
    } else {
        lines.push(Line::from(vec![
            Span::styled("/help", key),
            Span::styled(" 命令   ", subtle),
            Span::styled("⇥", key),
            Span::styled(" 知识库", subtle),
        ]));
    }

    // 居中面板（宽高不够时缩到可用空间），垂直位置居中偏上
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

fn build_entries_lines(chat: &ChatState, tick: u32, width: usize) -> LogicalLines {
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut thinking_targets: Vec<LineTarget> = Vec::new();
    let mut tool_targets: Vec<LineTarget> = Vec::new();
    let mut user_targets: Vec<LineTarget> = Vec::new();
    let mut spinner_rows: Vec<usize> = Vec::new();
    // 同类工具组一次算完（逐个条目现算是 O(N²)：一组 N 张同名卡算 N 次）
    let groups = crate::app::chat::tool_groups(&chat.entries);

    for (entry_idx, entry) in chat.entries.iter().enumerate() {
        match entry {
            ChatEntry::UserMessage { text } => {
                user_targets.push((lines.len(), entry_idx));
                // ❯ 提示符 + 首行文本同行，续行缩进 2。整块暗背景
                // （USER_MSG_BG）区分用户角色，并**铺满整行**——只盖文本长度
                // 会显成一条短色块，不成「块」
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
                    super::text::fill_bg(&mut l, width, theme::user_msg_bg());
                    lines.push(l);
                }
                if first {
                    // 空消息：仅 ❯
                    lines.push(Line::from(vec![Span::styled("❯ ", prompt_style)]));
                }
                // 对话单元间距：1 空行（全块统一；工具组从无空行拉宽到 1，即"拉宽一点点"）
                lines.push(Line::raw(""));
            }
            ChatEntry::AssistantText {
                text,
                thinking,
                parsed,
            } => {
                // 已完成的 thinking（glm reasoning / Claude thinking）：默认折叠摘要，点击展开
                if let Some(t) = thinking.as_ref().filter(|t| !t.is_empty()) {
                    let expanded = chat.thinking_open(ThinkingKey::Entry(entry_idx));
                    // 标题行始终可点击：折叠时是摘要行，展开时是 "思考（N行）▾" 标题行
                    thinking_targets.push((lines.len(), entry_idx));
                    if expanded {
                        // 展开：Thinking 标识 + 行数 + 淡色斜体全文（对标 CC）
                        lines.push(Line::from(vec![
                            Span::styled("∴ ", Style::default().fg(theme::subtle())),
                            Span::styled(
                                format!("Thinking…（{} 行 ▾）", t.lines().count()),
                                Style::default()
                                    .fg(theme::subtle())
                                    .add_modifier(Modifier::ITALIC),
                            ),
                        ]));
                        for line in t.lines() {
                            lines.push(Line::from(Span::styled(
                                format!("  {}", line),
                                Style::default()
                                    .fg(theme::subtle())
                                    .add_modifier(Modifier::ITALIC),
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
                        // 标识词先行（CC 的 ∴ Thinking…），预览随后
                        lines.push(Line::from(vec![
                            Span::styled("∴ ", Style::default().fg(theme::subtle())),
                            Span::styled(
                                "Thinking… ",
                                Style::default()
                                    .fg(theme::subtle())
                                    .add_modifier(Modifier::ITALIC),
                            ),
                            Span::styled(
                                preview,
                                Style::default()
                                    .fg(theme::subtle())
                                    .add_modifier(Modifier::ITALIC),
                            ),
                            Span::styled(ellipsis, Style::default().fg(theme::subtle())),
                            Span::styled(
                                format!("（{} 行 ▸）", t.lines().count()),
                                Style::default().fg(theme::subtle()),
                            ),
                        ]));
                    }
                }
                // 延迟解析 + 缓存：首次解析走 pulldown-cmark + syntect，后续只走 render
                let parsed_md = parsed.get_or_init(|| Arc::new(markdown::parse(text)));
                let mut md =
                    markdown::render_parsed(parsed_md, (width.saturating_sub(2)).max(20) as u16);
                // 去掉正文前导空行：模型常在 thinking 后换行再写正文（text 以 \n 开头），
                // markdown 会渲染出前导空行，造成 thinking 折叠行和正文之间出现不该有的空隙。
                while md
                    .first()
                    .is_some_and(|l| l.spans.iter().all(|s| s.content.is_empty()))
                {
                    md.remove(0);
                }
                // 助手消息：● gutter（首行）+ 2 空格续行，正文统一从第 3 列开始
                apply_assistant_gutter(&mut md);
                lines.extend(md);
                // 正文后 1 空行（agent 回复内部统一间距；对话单元由 user 消息 2 空行分隔）
                lines.push(Line::raw(""));
            }
            ChatEntry::SubAgentCard {
                summary,
                done,
                failed,
                tool_count,
                last_action,
                started,
                ..
            } => {
                // 树形两行（对标 Claude Code 的 AgentProgressLine）：运行中
                // ├─ 摘要 + 次行动作；落定 └─ 摘要 + 结果与历时
                let tree = if *done { "  └─ " } else { "  ├─ " };
                let mut spans = vec![
                    Span::styled(tree, Style::default().fg(theme::subtle())),
                    Span::styled("🧩 ", Style::default()),
                    Span::styled(
                        summary.clone(),
                        Style::default()
                            .fg(theme::text())
                            .add_modifier(Modifier::BOLD),
                    ),
                ];
                if *done {
                    let (tail, color) = if *failed {
                        (format!(" · 失败（{tool_count} 次工具）"), theme::error())
                    } else {
                        // 子 agent 一轮跑完回待机（可再派活）——不是永久完成
                        (
                            format!(
                                " · 本轮完成 · 待机（{tool_count} 次工具 · {}）",
                                super::text::fmt_elapsed(started.elapsed())
                            ),
                            theme::inactive(),
                        )
                    };
                    spans.push(Span::styled(tail, Style::default().fg(color)));
                } else if *tool_count > 0 {
                    spans.push(Span::styled(
                        format!(" · {tool_count} 次工具"),
                        Style::default().fg(theme::inactive()),
                    ));
                }
                lines.push(Line::from(spans));
                if !*done && !last_action.is_empty() {
                    lines.push(Line::from(vec![
                        Span::styled("  │  ⎿  ", Style::default().fg(theme::subtle())),
                        Span::styled(
                            super::text::truncate_width(last_action, 100),
                            Style::default().fg(theme::subtle()),
                        ),
                    ]));
                }
                lines.push(Line::raw(""));
            }
            ChatEntry::SystemInfo { text } => {
                // 系统提示：── 前缀弱化（分隔线角色），内容与正文同列。
                // 多行提示（/permissions 这类）每行都带前缀——此前整段塞一个
                // span，wrap 出来的续行落到第 1 列，破了「内容同列」的约定
                let style = Style::default().fg(theme::subtle());
                lines.extend(multiline_prefixed(text, "── ", style, style));
                lines.push(Line::raw(""));
            }
            ChatEntry::Error { text } => {
                // 错误：! 前缀 + 内容与正文同列（对齐其它消息类型）
                let text_style = Style::default().fg(theme::error());
                let prefix_style = text_style.add_modifier(Modifier::BOLD);
                lines.extend(multiline_prefixed(text, "! ", prefix_style, text_style));
                lines.push(Line::raw(""));
            }
            ChatEntry::ToolCard { .. } => {
                // 同类工具组：相邻 ≥2 张同名卡折成一行（点击组行展开逐卡；对齐
                // Claude Code——长任务的连续读文件/搜索不再刷屏）
                if let Some((start, len)) = groups.get(entry_idx).copied().flatten() {
                    if entry_idx == start {
                        // 分组展开判据与点击翻转同源（ChatState::group_open）
                        let open = chat.group_open(
                            start,
                            crate::app::chat::group_is_edit(&chat.entries, start, len),
                        );
                        tool_targets.push((lines.len(), start));
                        line_sink(&mut lines, &mut tool_targets, &mut spinner_rows)
                            .group_header(chat, tick, start, len, open);
                        if open {
                            // 展开态：逐卡渲染（各卡自带各自的折叠摘要）
                            for i in start..start + len {
                                line_sink(&mut lines, &mut tool_targets, &mut spinner_rows)
                                    .tool_card(chat, tick, width, i, &chat.entries[i]);
                            }
                        }
                        lines.push(Line::raw(""));
                    }
                    // 组员卡：组首已统一渲染整组，跳过
                } else {
                    line_sink(&mut lines, &mut tool_targets, &mut spinner_rows)
                        .tool_card(chat, tick, width, entry_idx, entry);
                    // 工具调用后 1 空行：与下一块分隔
                    lines.push(Line::raw(""));
                }
            }
        }
    }

    LogicalLines {
        lines,
        thinking_targets,
        tool_targets,
        user_targets,
        spinner_rows,
    }
}

/// 完整视觉行（任意对话视图的选区文本提取源；跨窗口选中也能完整复制）。
/// 复制是低频操作，现场重建一次全量——段序与渲染时一致：
/// entries → 思考段 → 正文稳定前缀 → 正文尾部
pub fn full_visual_of(chat: &mut ChatState, tick: u32, width: usize) -> Vec<Line<'static>> {
    let width = width.max(1);
    let built = build_entries_lines(chat, tick, width);
    let mut visual = layout::wrap_lines_with_offsets(&built.lines, width).0;
    let (head, tail) = build_streaming_visual(chat, width);
    visual.extend(head);
    if let Some(c) = chat.streaming_cache.as_ref() {
        visual.extend(c.visual.iter().cloned());
    }
    visual.extend(tail);
    visual
}

/// 助手正文的 gutter：首行 ●、续行 2 空格——正文统一从第 3 列开始。
/// 流式与完成态共用同一份（此前流式无 gutter，回复落定的那一帧整段
/// 右跳 2 列，正在读的位置发生位移）
/// 续行 gutter：只补两空格缩进（用于 streaming 尾部——首行的 ● 已经在
/// 前缀缓存里，尾部若再按首行处理会多出一个 ●）
fn apply_continuation_gutter(lines: &mut [Line<'static>]) {
    for line in lines.iter_mut() {
        let mut spans = std::mem::take(&mut line.spans);
        let mut prefix = vec![Span::styled("  ", Style::default())];
        prefix.append(&mut spans);
        line.spans = prefix;
    }
}

fn apply_assistant_gutter(lines: &mut [Line<'static>]) {
    for (i, line) in lines.iter_mut().enumerate() {
        let mut spans = std::mem::take(&mut line.spans);
        let mut prefix = if i == 0 {
            vec![Span::styled("● ", Style::default().fg(theme::text()))]
        } else {
            vec![Span::styled("  ", Style::default())]
        };
        prefix.append(&mut spans);
        line.spans = prefix;
    }
}

/// streaming 段拆成三段视觉行：思考段 / 正文稳定前缀（StreamingCache 里）/
/// 正文尾部 + 光标。中间那段从缓存直读，窗口按段切片——前缀整段不 clone、
/// 不重新 gutter、不重新 wrap
///
/// 返回 (头段, 尾段)：调用方按 [entries, 头段, 前缀缓存, 尾段] 四段拼窗口
fn build_streaming_visual(
    chat: &mut ChatState,
    width: usize,
) -> (Vec<Line<'static>>, Vec<Line<'static>>) {
    let w = (width.saturating_sub(2)).max(20) as u16;
    let mut head: Vec<Line<'static>> = Vec::new();
    let mut tail: Vec<Line<'static>> = Vec::new();

    // 思考段：生成中默认折叠——只在单行里实时尾随最新文本，不再把整段思考
    // 顶上去；点击那一行展开全文（展开/收起与已完成条目同一套规则）
    if !chat.streaming_thinking.is_empty() {
        let style = Style::default()
            .fg(theme::subtle())
            .add_modifier(Modifier::ITALIC);
        let mut lines = Vec::new();
        if chat.thinking_open(ThinkingKey::Streaming) {
            lines.push(Line::from(vec![
                Span::styled("∴ ", Style::default().fg(theme::subtle())),
                Span::styled(
                    format!(
                        "Thinking…（{} 行 ▾）",
                        chat.streaming_thinking.lines().count()
                    ),
                    style,
                ),
            ]));
            for line in chat.streaming_thinking.lines() {
                lines.push(Line::from(Span::styled(format!("  {}", line), style)));
            }
        } else {
            lines.push(collapsed_streaming_thinking(
                &chat.streaming_thinking,
                width,
            ));
        }
        lines.push(Line::raw(""));
        head.extend(layout::wrap_lines_with_offsets(&lines, width).0);
    }

    // 流式正文（带光标块）：与完成态同款 gutter——落定不跳列
    if !chat.streaming_text.is_empty() {
        let stable = crate::ui::markdown::stable_prefix_len(&chat.streaming_text);
        let rebuild = match &chat.streaming_cache {
            Some(c) => {
                c.width != w || c.stable_len != stable || chat.streaming_text.len() < c.stable_len
            }
            None => true,
        };
        if rebuild {
            let prefix = &chat.streaming_text[..stable];
            let mut md = if prefix.is_empty() {
                Vec::new()
            } else {
                markdown::render_parsed(&markdown::parse(prefix), w)
            };
            apply_assistant_gutter(&mut md);
            let visual = layout::wrap_lines_with_offsets(&md, width).0;
            chat.streaming_cache = Some(crate::app::chat::StreamingCache {
                stable_len: stable,
                width: w,
                visual,
            });
        }
        let cache = chat
            .streaming_cache
            .as_ref()
            .expect("缓存必经上方 ensure 建立");
        if cache.stable_len < chat.streaming_text.len() {
            let tail_text = &chat.streaming_text[cache.stable_len..];
            let mut md = markdown::render_parsed(&markdown::parse(tail_text), w);
            // 前缀为空时尾部就是首行：带 ● gutter；否则一律续行缩进
            if cache.stable_len == 0 {
                apply_assistant_gutter(&mut md);
            } else {
                apply_continuation_gutter(&mut md);
            }
            tail.extend(layout::wrap_lines_with_offsets(&md, width).0);
        }
        tail.push(Line::from(Span::styled(
            "  ▍",
            Style::default().fg(theme::accent()),
        )));
    }
    (head, tail)
}

/// 折叠态流式思考的单行：∴ Thinking… + 最新文本末尾 + 展开提示 ▸。
/// 生成中默认走这条——思考内容在那一行里流动，而不是整段顶上去。
/// 尾随窗口按可用宽度截断，保证这一行不换行（点击目标按单行定位）；
/// 句间空白压平——思考文本是多行的，单行视图只认一行
fn collapsed_streaming_thinking(text: &str, width: usize) -> Line<'static> {
    let style = Style::default()
        .fg(theme::subtle())
        .add_modifier(Modifier::ITALIC);
    let prefix = "∴ Thinking… ";
    let suffix = " ▸";
    let avail =
        width.saturating_sub(UnicodeWidthStr::width(prefix) + UnicodeWidthStr::width(suffix));
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    Line::from(vec![
        Span::styled("∴ ", Style::default().fg(theme::subtle())),
        Span::styled("Thinking… ", style),
        Span::styled(super::text::truncate_width_tail(&flat, avail), style),
        Span::styled(" ▸", Style::default().fg(theme::subtle())),
    ])
}

// ─── 工具卡渲染（单卡 + 同类组）────────────────────────────────

/// 同类工具组的组行：状态点 + ▸/▾ + name ×N（+ 失败数 / 进行中耗时）。
/// 点击组行 toggle 整组（target 在调用处登记）
/// 整行着卡片底色并铺满到内容宽（工具卡的状态底色编码——Pi/Codex 同款；
/// diff 变更行自带底色，不走这里）
/// 多行文本逐行加前缀（系统提示 / 错误）。整段塞进一个 span 的话，超宽由
/// wrap 断行，续行不带前缀、落到第 1 列——破了「所有消息类型的内容从同一列
/// 开始」的全局约定（/permissions 这类多行输出整段错列）
fn multiline_prefixed(
    text: &str,
    prefix: &'static str,
    prefix_style: Style,
    text_style: Style,
) -> Vec<Line<'static>> {
    if text.is_empty() {
        return vec![Line::from(Span::styled(prefix, prefix_style))];
    }
    text.lines()
        .map(|l| {
            Line::from(vec![
                Span::styled(prefix, prefix_style),
                Span::styled(l.to_string(), text_style),
            ])
        })
        .collect()
}

/// 展开态单卡最多铺多少视觉行（含折行后的续行）：约一屏上下。超出的收进
/// 「还有 N 行」提示；Ctrl+O（展开全部）不设上限
const EXPANDED_MAX_ROWS: usize = 20;

/// 带前缀的行入列：首行用 first_prefix（`  ⎿ ` 结果 / `  $ ` 命令），折行
/// 续行缩进四空格。底色只认 style 自带的（diff 的增/删行有红/绿底，
/// 铺满整行；普通行无底）——工具卡不再整卡上一个状态色块
fn push_prefixed(
    lines: &mut Vec<Line<'static>>,
    text: &str,
    style: Style,
    width: usize,
    first: bool,
    first_prefix: &'static str,
) {
    let prefix = if first { first_prefix } else { "    " };
    let mut line = Line::from(vec![
        Span::styled(prefix, Style::default().fg(theme::subtle())),
        Span::styled(text.to_string(), style),
    ]);
    if let Some(bg) = style.bg {
        super::text::fill_bg(&mut line, width, bg);
    }
    lines.push(line);
}

/// 结果行入列：首行 `  ⎿ ` 打头，折行续行缩进四空格
fn push_result_line(
    lines: &mut Vec<Line<'static>>,
    text: &str,
    style: Style,
    width: usize,
    first: bool,
) {
    push_prefixed(lines, text, style, width, first, "  ⎿ ");
}

/// shell 卡的命令行：`  $ <command>` 首行、折行续行四空格。命令是「跑了什么」，
/// 用正文色（比摘要亮一档），与结果区一眼分开
fn push_command_line(lines: &mut Vec<Line<'static>>, cmd: &str, width: usize) {
    let chunk_w = width.saturating_sub(4).max(1);
    let chunks = super::text::split_width(cmd, chunk_w, 2000);
    let style = Style::default().fg(theme::text());
    if chunks.is_empty() {
        push_prefixed(lines, "", style, width, true, "  $ ");
    }
    for (i, c) in chunks.iter().enumerate() {
        push_prefixed(lines, c, style, width, i == 0, "  $ ");
    }
}

/// diff 行样式：首行（统计 / 说明）与含 U+2212 的统计行一律弱色，@@ 头高亮，
/// +/- 行着色，其余上下文行 inactive。历史格式里统计行混在第 2 行，曾被当
/// 「新增行」整行染绿
fn diff_line_style(line: &str, idx: usize) -> Style {
    if line.starts_with("@@") {
        Style::default()
            .fg(theme::accent())
            .add_modifier(Modifier::BOLD)
    } else if idx == 0 || line.contains('−') {
        Style::default().fg(theme::subtle())
    } else if line.starts_with('+') {
        Style::default()
            .fg(theme::success())
            .bg(theme::diff_added_bg())
    } else if line.starts_with('-') {
        Style::default()
            .fg(theme::error())
            .bg(theme::diff_deleted_bg())
    } else {
        Style::default().fg(theme::inactive())
    }
}

/// 构建期的落点：逻辑行、点击目标、spinner 行登记。三个 push_* 写的是同一批，
/// 打包传递（参数超 7 个既过不了 clippy，也确实难读）
struct LineSink<'a> {
    lines: &'a mut Vec<Line<'static>>,
    tool_targets: &'a mut Vec<LineTarget>,
    spinner_rows: &'a mut Vec<usize>,
}

/// 工具卡分支的落点（三处都要写，打包传；借用在单次调用内结束）
fn line_sink<'a>(
    lines: &'a mut Vec<Line<'static>>,
    tool_targets: &'a mut Vec<LineTarget>,
    spinner_rows: &'a mut Vec<usize>,
) -> LineSink<'a> {
    LineSink {
        lines,
        tool_targets,
        spinner_rows,
    }
}

impl LineSink<'_> {
    /// 同类工具组的组行：状态点 + ▸/▾ + name ×N（+ 失败数 / 进行中耗时）。
    /// 点击组行 toggle 整组（target 在调用处登记）
    fn group_header(
        &mut self,
        chat: &ChatState,
        tick: u32,
        start: usize,
        len: usize,
        open: bool,
    ) {
        let LineSink {
            lines,
            spinner_rows,
            ..
        } = self;
        let mut running = false;
        let mut errors = 0u32;
        let mut name = "";
        for e in &chat.entries[start..start + len] {
            if let ChatEntry::ToolCard {
                name: n, status, ..
            } = e
            {
                name = n;
                match status {
                    ToolCallStatus::Running => running = true,
                    ToolCallStatus::Error => errors += 1,
                    ToolCallStatus::Done => {}
                }
            }
        }
        let (dot, color) = if running {
            (
                super::text::spinner_char(tick).to_string(),
                theme::warning(),
            )
        } else if errors > 0 {
            ("●".to_string(), theme::error())
        } else {
            ("●".to_string(), theme::success())
        };
        let arrow = if open { "▾" } else { "▸" };
        let dot_style = Style::default().fg(color).add_modifier(Modifier::BOLD);
        let name_style = Style::default()
            .fg(theme::text())
            .add_modifier(Modifier::BOLD);
        // 组头用动词（时态随组内是否有卡在跑）：`▸ Read ×3`——与单卡标题同源
        let verb = super::text::tool_verb(name, running);
        let mut spans = vec![
            Span::styled(format!("{dot} "), dot_style),
            Span::styled(format!("{arrow} {verb} ×{len}"), name_style),
        ];
        // 进行中显示组内最早一张的耗时（整组跑了多久）
        if running
            && let Some(earliest) = chat.entries[start..start + len]
                .iter()
                .filter_map(|e| {
                    if let ChatEntry::ToolCard { started, .. } = e {
                        Some(*started)
                    } else {
                        None
                    }
                })
                .min()
        {
            spans.push(Span::styled(
                format!(" {}", super::text::fmt_elapsed(earliest.elapsed())),
                Style::default().fg(theme::subtle()),
            ));
        }
        if errors > 0 {
            spans.push(Span::styled(
                format!("  ✗{errors}"),
                Style::default().fg(theme::error()),
            ));
        }
        if running {
            spinner_rows.push(lines.len());
        }
        lines.push(Line::from(spans));
    }

    /// 单张工具卡：标题行（状态点 + 工具名 + 参数摘要，点击折叠/展开）+
    /// 结果区（折叠 = 单行摘要 ▲⎿；展开 = diff 着色或前几行）+ 尾部空行
    /// 单张工具卡：标题行（状态点 + 工具名 + 参数摘要，点击折叠/展开）+
    /// 结果区（折叠 = 单行摘要；展开 = diff 着色或前几行）+ 尾部空行
    fn tool_card(
        &mut self,
        chat: &ChatState,
        tick: u32,
        width: usize,
        entry_idx: usize,
        card: &ChatEntry,
    ) {
        let LineSink {
            lines,
            tool_targets,
            spinner_rows,
        } = self;
        let ChatEntry::ToolCard {
            name,
            args_summary,
            status,
            result,
            summary,
            progress,
            started,
            ..
        } = card
        else {
            return;
        };
        // 状态点（2 列，对齐助手 ● gutter）：执行中 spinner 帧 + 已耗时 / 完成●绿 / 失败●红。
        // 语义色由圆点承载（对标 Claude Code：成功静——只是绿点；失败响——工具名
        // 一起标红；运行中 spinner + 耗时）
        let (dot, dot_color, name_color) = match status {
            ToolCallStatus::Running => (
                super::text::spinner_char(tick).to_string(),
                theme::warning(),
                theme::text(),
            ),
            ToolCallStatus::Done => ("●".to_string(), theme::success(), theme::text()),
            ToolCallStatus::Error => ("●".to_string(), theme::error(), theme::error()),
        };
        // 执行中显示已耗时（长命令一眼看出卡没卡；随 tick 每帧刷新）
        let elapsed_span = if matches!(status, ToolCallStatus::Running) {
            Span::styled(
                format!(" {}", super::text::fmt_elapsed(started.elapsed())),
                Style::default().fg(theme::subtle()),
            )
        } else {
            Span::raw("")
        };
        // 折叠状态与「能不能点」：有结果才可展开；编辑类工具默认展开
        //（对标 Claude Code：点击标题行展开/收起；Ctrl+O 全局开关）
        let has_result = result.is_some();
        let expanded = has_result && chat.tool_open(entry_idx, name);
        // 标题行可点击 toggle 折叠（有结果才记录点击目标）
        if has_result {
            tool_targets.push((lines.len(), entry_idx));
        }
        // 结果文本先剥 ANSI（进程输出带颜色码时直进 ratatui 是乱码）；折叠摘要：
        // 工具自报 summary 优先，历史重建的卡退回按名计算
        let clean = result.as_ref().map(|r| super::text::strip_ansi(r));
        let card_summary = summary
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                clean
                    .as_deref()
                    .map(|c| tool_summary(name, c))
                    .unwrap_or_default()
            });
        // 箭头是「这里能点开 / 收回去」的唯一可见提示：没有它，展开态的用户
        // 不知道点哪儿能收起（组头一直有箭头，单卡此前只在折叠摘要行上有）
        let toggle = if !has_result {
            "  "
        } else if expanded {
            "▾ "
        } else {
            "▸ "
        };
        // 标题行：**动词打头**（进行时 Running / 完成时 Ran——一眼分得出跑没跑完），
        // 后面跟「做了什么」：shell 卡跟模型给的一句话摘要——运行中即显示
        //（`⠋ Running 跑一遍测试`，来自 description 参数），完成时换成「完成：…」；
        // 命令始终另有 `$ 命令` 行。其余卡跟关键参数（`● ▸ Read (a.md)`）。
        // 工具名不再冗余出现（动词本身区分了工具）
        let is_shell = name == "shell_exec";
        let verb = super::text::tool_verb(name, matches!(status, ToolCallStatus::Running));
        let mut title_spans = vec![
            Span::styled(
                format!("{dot} "),
                Style::default().fg(dot_color).add_modifier(Modifier::BOLD),
            ),
            Span::styled(toggle, Style::default().fg(theme::accent())),
            Span::styled(
                verb.to_string(),
                Style::default().fg(name_color).add_modifier(Modifier::BOLD),
            ),
        ];
        if is_shell {
            // 动词后跟摘要（模型给的一句话说明最人类可读）
            if !card_summary.is_empty() {
                title_spans.push(Span::styled(
                    format!(" {card_summary}"),
                    Style::default().fg(name_color),
                ));
            }
        } else if !args_summary.is_empty() {
            // 参数按标题行剩余宽度截断：整行不换行，续行不掉到第 1 列
            let args_budget = width
                .saturating_sub(2 + 2 + UnicodeWidthStr::width(verb) + elapsed_span.width() + 3)
                .max(8);
            title_spans.push(Span::styled(
                format!(" ({})", super::text::truncate_path(args_summary, args_budget)),
                Style::default().fg(theme::subtle()),
            ));
        }
        title_spans.push(elapsed_span);
        if matches!(status, ToolCallStatus::Running) {
            spinner_rows.push(lines.len());
        }
        lines.push(Line::from(title_spans));
        // 执行中的进度行（ToolProgress 事件；仅 Running 态显示）
        if matches!(status, ToolCallStatus::Running)
            && let Some(p) = progress
        {
            lines.push(Line::from(vec![
                Span::styled("  · ", Style::default().fg(theme::warning())),
                Span::styled(
                    super::text::truncate_width(p, 80),
                    Style::default().fg(theme::subtle()),
                ),
            ]));
        }
        // shell 命令：`  $ <命令>` 紧贴标题给出——运行中也看得见在跑什么，不必等
        // 有结果。与标题行同为一处开合入口（有结果时点击它也能展开/收起）
        if let Some(cmd) = is_shell
            .then_some(args_summary.as_str())
            .filter(|c| !c.is_empty())
        {
            if has_result {
                tool_targets.push((lines.len(), entry_idx));
            }
            push_command_line(lines, cmd, width);
        }
        if result.is_some() {
            let clean = clean.as_deref().unwrap_or_default();
            if !expanded {
                // 非 shell：折叠给 `  ⎿ <摘要>` 一行；shell 的摘要已在标题、命令已在
                // 上方，不再重复
                if !is_shell {
                    tool_targets.push((lines.len(), entry_idx));
                    push_result_line(
                        lines,
                        &card_summary,
                        Style::default().fg(theme::subtle()),
                        width,
                        true,
                    );
                }
            } else {
                // 展开：完整结果，但**受行数上限约束**——几百行的读取结果展开后
                // 把整屏对话顶走，是这个视图此前最烦人的地方（普通结果只给 5 行
                // 且不说还有多少；diff 又不设限，两个极端）。现在统一：单卡最多
                // 铺 EXPANDED_MAX_ROWS 行，其余收进「还有 N 行」，Ctrl+O 不设限
                let res_style = match status {
                    ToolCallStatus::Error => Style::default().fg(theme::error()),
                    _ => Style::default().fg(theme::subtle()),
                };
                // 编辑类工具做 diff 着色（统计行 + unified diff）
                let is_diff = is_edit_tool(name) && clean.lines().count() >= 2;
                let mut prepared: Vec<(String, Style)> = clean
                    .lines()
                    .enumerate()
                    .map(|(i, l)| {
                        let style = if is_diff {
                            diff_line_style(l, i)
                        } else {
                            res_style
                        };
                        (l.to_string(), style)
                    })
                    .collect();
                if prepared.is_empty() {
                    prepared.push((
                        "（无输出）".to_string(),
                        Style::default().fg(theme::inactive()),
                    ));
                }
                // 每行按可用宽度切成若干视觉行（悬挂缩进：首行 `  ⎿ `、续行四
                // 空格）。整行交给 Paragraph 兜底折行时续行会掉到第 1 列
                let chunk_w = width.saturating_sub(4).max(1);
                let mut budget = if chat.all_expanded {
                    usize::MAX
                } else {
                    EXPANDED_MAX_ROWS
                };
                let mut shown = 0usize;
                for (text, style) in &prepared {
                    // 多切一段用来判断「这一行放不放得下」
                    let cap = if chat.all_expanded {
                        2000
                    } else {
                        budget.min(EXPANDED_MAX_ROWS).saturating_add(1)
                    };
                    if cap == 0 {
                        break;
                    }
                    let chunks = super::text::split_width(text, chunk_w, cap);
                    if chunks.len() > budget {
                        break;
                    }
                    budget -= chunks.len();
                    if chunks.is_empty() {
                        push_result_line(lines, "", *style, width, true);
                    }
                    for (i, chunk) in chunks.iter().enumerate() {
                        push_result_line(lines, chunk, *style, width, i == 0);
                    }
                    shown += 1;
                }
                if shown < prepared.len() {
                    let hidden = prepared.len() - shown;
                    lines.push(Line::from(vec![
                        Span::styled("  ⎿ ", Style::default().fg(theme::subtle())),
                        Span::styled(
                            format!("… 还有 {hidden} 行（⌃O 展开全部）"),
                            Style::default().fg(theme::inactive()),
                        ),
                    ]));
                }
            }
        }
        // 工具调用后 1 空行：与下一块分隔
        lines.push(Line::raw(""));
    }
}

/// 工具折叠摘要：按工具语义化（避免拿内容首行当摘要——file_read 首行是带行号的内容，
/// 又长又没信息量）。apply_patch 用 diff 统计（+N −M），读/搜类用行数，其余截短首行。
fn tool_summary(name: &str, res: &str) -> String {
    match name {
        "apply_patch" => {
            // diff 统计 "+N −M"（U+2212 只在统计行出现）：按内容找前几行，
            // 不按行号猜——新格式在首行，历史会话里的旧格式在说明行之后
            for line in res.lines().take(3) {
                let s = line.trim();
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
    use crate::app::{ChatEntry, ToolCallStatus};
    use crate::test_support::test_app;
    use ratatui::layout::Rect;

    #[test]
    fn tool_summary_semantics() {
        // file_read → 行数；编辑类（apply_patch）→ diff 统计；其他 → 首行截短
        assert_eq!(
            tool_summary("file_read", "  1\thello\n  2\tworld\n"),
            "读取 2 行"
        );
        assert_eq!(
            tool_summary(
                "apply_patch",
                "Applied 2 hunk(s) in src/main.rs:\n+3 −1\n@@ -1,5 +1,7 @@"
            ),
            "+3 −1"
        );
        assert_eq!(tool_summary("grep", "a.md:1: x\na.md:2: y"), "2 个匹配");
        assert_eq!(tool_summary("grep", "No matches."), "无匹配");
        assert_eq!(tool_summary("shell_exec", "hello"), "hello");
    }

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

    /// 分段渲染（思考段 / 正文稳定前缀缓存 / 正文尾部）必须与「整段现算」
    /// 逐行一致——缓存命中与否只该影响耗时，不该影响画面。参照实现照抄
    /// 重构前的做法（一次性 gutter + 一次性 wrap）
    #[tokio::test]
    async fn streaming_segments_match_whole_render() {
        let mut app = test_app().await;
        app.main.chat.streaming_thinking = "先想想
再想想"
            .into();
        app.main.chat.streaming_text = "开头一段。

```rust
let a = 1;
```

第二段还在写"
            .into();
        let width = 60usize;

        // 参照：整段现算（旧路径）。思考段生成中默认折叠——单行实时尾随
        let mut lines = build_entries_lines(&app.main.chat, app.tick_frame, width).lines;
        lines.push(collapsed_streaming_thinking(
            &app.main.chat.streaming_thinking,
            width,
        ));
        lines.push(Line::raw(""));
        let the_w = (width - 2).max(20) as u16;
        let mut md =
            markdown::render_parsed(&markdown::parse(&app.main.chat.streaming_text), the_w);
        apply_assistant_gutter(&mut md);
        lines.extend(md);
        lines.push(Line::from(Span::styled(
            "  ▍",
            Style::default().fg(theme::accent()),
        )));
        let want = layout::wrap_lines_with_offsets(&lines, width).0;

        let got = full_visual_of(&mut app.main.chat, app.tick_frame, width);
        assert_eq!(got.len(), want.len(), "行数不一致（分段拼接漏行/多行）");
        for (i, (g, w)) in got.iter().zip(want.iter()).enumerate() {
            assert_eq!(g.to_string(), w.to_string(), "第 {i} 行不一致");
        }
    }

    /// 生成中的 thinking 默认折叠成一行（实时尾随最新文本），点击展开全文——
    /// 旧行为是流式直接把全部思考行铺开（把整段思考顶上去）
    #[test]
    fn streaming_thinking_folds_to_one_line_until_expanded() {
        let mut chat = ChatState::new();
        let head_text = "头".repeat(60);
        chat.streaming_thinking = format!("{head_text}\n真正的结尾在此 END");
        let rows = |c: &mut ChatState| -> Vec<String> {
            build_streaming_visual(c, 80)
                .0
                .iter()
                .map(|l| l.to_string())
                .collect()
        };
        let collapsed = rows(&mut chat);
        assert_eq!(collapsed.len(), 2, "折叠态：一行 Thinking + 一行空行");
        assert!(collapsed[0].contains("Thinking…"), "{:?}", collapsed[0]);
        assert!(
            collapsed[0].contains("END"),
            "尾随最新文本：{:?}",
            collapsed[0]
        );
        assert!(
            collapsed[0].chars().count() <= 80,
            "单行内容按宽截断，不换行：{:?}",
            collapsed[0]
        );

        chat.toggle_thinking(ThinkingKey::Streaming);
        let expanded = rows(&mut chat);
        assert!(expanded.len() > 2, "展开后逐行铺开：{expanded:?}");
        // 全文按宽折行，逐行比对会漏——拼接后应含首行原文
        assert!(expanded.concat().contains(&head_text), "展开应含首行全文");
    }

    /// 展开态：单卡最多铺 EXPANDED_MAX_ROWS 行，其余收进「还有 N 行」——
    /// 几百行的读取结果不该把整屏对话顶走，也不该像旧版那样只给 5 行还不说
    /// 被截断；Ctrl+O（展开全部）则一行不少
    #[tokio::test]
    async fn expanded_tool_card_caps_rows_and_notes_the_rest() {
        let mut app = test_app().await;
        let body: String = (1..=100)
            .map(|i| {
                format!(
                    "行 {i}
"
                )
            })
            .collect();
        app.main.chat.push_entry(ChatEntry::ToolCard {
            id: "t1".into(),
            name: "file_read".into(),
            args_summary: "big.txt".into(),
            status: ToolCallStatus::Done,
            result: Some(body),
            summary: Some("读取 100 行".into()),
            progress: None,
            started: std::time::Instant::now(),
        });
        app.main.chat.tool_expanded.insert(0);
        let rows = |chat: &crate::app::ChatState| -> Vec<String> {
            build_entries_lines(chat, 0, 80)
                .lines
                .iter()
                .map(|l| l.to_string())
                .collect()
        };
        let capped = rows(&app.main.chat);
        assert!(
            capped.len() <= 24,
            "单卡行数受上限约束，实际 {}",
            capped.len()
        );
        assert!(
            capped
                .iter()
                .any(|l| l.contains("还有") && l.contains("行")),
            "要说明还剩多少行: {capped:?}"
        );

        // 展开全部：100 行结果一行不少
        app.main.chat.all_expanded = true;
        let all = rows(&app.main.chat);
        let content: Vec<&String> = all.iter().filter(|l| l.starts_with("  ⎿ ")).collect();
        assert!(
            content.len() >= 100,
            "展开全部应包含所有结果行: {}",
            content.len()
        );
    }

    /// 结果行的折行续行要悬挂缩进（四空格），不是掉到第 1 列另起一块
    #[tokio::test]
    async fn long_result_line_indents_continuation() {
        let mut app = test_app().await;
        let long = "x".repeat(300);
        app.main.chat.push_entry(ChatEntry::ToolCard {
            id: "t1".into(),
            name: "file_read".into(),
            args_summary: "wide.txt".into(),
            status: ToolCallStatus::Done,
            result: Some(long),
            summary: None,
            progress: None,
            started: std::time::Instant::now(),
        });
        app.main.chat.tool_expanded.insert(0);
        let lines: Vec<String> = build_entries_lines(&app.main.chat, 0, 40)
            .lines
            .iter()
            .map(|l| l.to_string())
            .collect();
        let first = lines
            .iter()
            .position(|l| l.starts_with("  ⎿ "))
            .expect("结果首行");
        assert!(lines[first + 1].starts_with("    "), "续行缩进四空格");
        assert!(!lines[first + 1].starts_with("  ⎿"), "续行不重复连接符");
    }

    /// 折叠态的摘要行优先用**工具自报的 summary**（模型给的一句话说明由它带
    /// 上来），拿不到才退回按工具名算——这是「自然语言说明」在卡片上显形的
    /// 那条路径，它一断，用户看到的就是裸命令
    #[tokio::test]
    async fn folded_card_prefers_tool_reported_summary() {
        let mut app = test_app().await;
        app.main.chat.push_entry(ChatEntry::ToolCard {
            id: "t1".into(),
            name: "shell_exec".into(),
            args_summary: "cargo test --all".into(),
            status: ToolCallStatus::Done,
            result: Some("ok".into()),
            summary: Some("完成：跑一遍测试".into()),
            progress: None,
            started: std::time::Instant::now(),
        });
        let lines: Vec<String> = build_entries_lines(&app.main.chat, 0, 80)
            .lines
            .iter()
            .map(|l| l.to_string())
            .collect();
        assert!(
            lines.iter().any(|l| l.contains("跑一遍测试")),
            "折叠摘要行应显示模型给的一句话说明: {lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.contains("cargo test --all")),
            "标题仍保留命令本身: {lines:?}"
        );
    }

    /// shell 卡：标题 = **模型给的人类可读摘要**（`完成：…`），命令另起 `$ 命令` 行；
    /// 展开 = 摘要 + 命令 + 完整输出。这是用户确认「对人类阅读友好」的形态
    #[tokio::test]
    async fn shell_card_shows_summary_and_command_then_output() {
        let mut app = test_app().await;
        app.main.chat.push_entry(ChatEntry::ToolCard {
            id: "t1".into(),
            name: "shell_exec".into(),
            args_summary: "cargo test --all".into(),
            status: ToolCallStatus::Done,
            result: Some("test result: ok\nyes\n".into()),
            summary: Some("完成：跑一遍测试".into()),
            progress: None,
            started: std::time::Instant::now(),
        });
        let rows = |c: &crate::app::ChatState| -> Vec<String> {
            build_entries_lines(c, 0, 80)
                .lines
                .iter()
                .map(|l| l.to_string())
                .collect()
        };
        let folded = rows(&app.main.chat);
        // 标题 = 摘要（shell 卡工具名冗余，不出现）
        assert!(
            folded[0].contains("完成：跑一遍测试"),
            "标题应是摘要: {folded:?}"
        );
        assert!(
            !folded[0].contains("shell_exec"),
            "shell 标题不该出现工具名: {folded:?}"
        );
        // 命令另起 `$ 命令` 行
        assert!(
            folded.iter().any(|l| l.contains("$ cargo test --all")),
            "应有 `$ 命令` 行: {folded:?}"
        );
        assert!(
            !folded.iter().any(|l| l.contains("test result")),
            "折叠态不铺输出: {folded:?}"
        );

        // 展开：摘要 + 命令 + 完整输出
        app.main.chat.tool_expanded.insert(0);
        let expanded = rows(&app.main.chat);
        assert!(expanded.iter().any(|l| l.contains("完成：跑一遍测试")));
        assert!(expanded.iter().any(|l| l.contains("$ cargo test --all")));
        assert!(
            expanded.iter().any(|l| l.contains("test result")),
            "展开含完整输出: {expanded:?}"
        );
    }

    /// 运行中的 shell 卡：标题是动词 `Running`（尚无摘要），**命令立刻可见**
    ///（`$ 命令` 行），不必等有结果——此前只给一个光秃秃的动词，看不出在跑什么
    #[tokio::test]
    async fn running_shell_card_shows_command() {
        let mut app = test_app().await;
        app.main.chat.push_entry(ChatEntry::ToolCard {
            id: "t1".into(),
            name: "shell_exec".into(),
            args_summary: "cargo test --all".into(),
            status: ToolCallStatus::Running,
            result: None,
            // 运行中就有摘要（来自 description 参数）——不必等结束
            summary: Some("跑一遍测试".into()),
            progress: None,
            started: std::time::Instant::now(),
        });
        let lines: Vec<String> = build_entries_lines(&app.main.chat, 0, 80)
            .lines
            .iter()
            .map(|l| l.to_string())
            .collect();
        let joined = lines.join("\n");
        assert!(
            lines[0].contains("Running"),
            "运行中 shell 标题是动词 Running: {lines:?}"
        );
        assert!(
            lines[0].contains("跑一遍测试"),
            "运行中就要显示摘要（description）: {lines:?}"
        );
        assert!(
            joined.contains("$ cargo test --all"),
            "运行中也要看得见命令: {lines:?}"
        );
    }

    /// ToolCallBegin 把模型的一句话说明（description 参数）种进卡的 summary——
    /// 运行中即可显示；完成后由 ToolCallEnd 的「完成：…」覆盖
    #[tokio::test]
    async fn tool_begin_seeds_summary_from_description() {
        let mut app = test_app().await;
        app.main.chat.apply_event(&wem_protocol::event::AgentEvent::ToolCallBegin {
            id: "t1".into(),
            name: "shell_exec".into(),
            args: serde_json::json!({"command": "cargo test", "description": "跑一遍测试"}),
        });
        let summary = app
            .main
            .chat
            .entries
            .iter()
            .rev()
            .find_map(|e| match e {
                ChatEntry::ToolCard { summary, .. } => Some(summary.clone()),
                _ => None,
            })
            .flatten();
        assert_eq!(
            summary.as_deref(),
            Some("跑一遍测试"),
            "运行中的卡应带上 description 作摘要"
        );
    }

    /// 完成态 shell 卡可点击开合（用户要求「支持点击折叠展开细节」）：标题行与
    /// `$ 命令` 行都要登记为开合入口
    #[tokio::test]
    async fn shell_card_is_clickable_when_done() {
        let mut app = test_app().await;
        app.main.chat.push_entry(ChatEntry::ToolCard {
            id: "t1".into(),
            name: "shell_exec".into(),
            args_summary: "cargo test --all".into(),
            status: ToolCallStatus::Done,
            result: Some("ok".into()),
            summary: Some("完成：跑一遍测试".into()),
            progress: None,
            started: std::time::Instant::now(),
        });
        let LogicalLines { tool_targets, .. } = build_entries_lines(&app.main.chat, 0, 80);
        assert!(
            tool_targets.len() >= 2,
            "标题行与 `$ 命令` 行都应可点击开合: {tool_targets:?}"
        );
        // 点击 → 展开（toggle 走同一份判据）
        app.main.chat.toggle_tool(0, "shell_exec");
        assert!(
            app.main.chat.tool_open(0, "shell_exec"),
            "点击后应展开"
        );
    }

    /// shell 命令**不成组**：两条不同的命令各自成行（折成「Running ×2」会把命令
    /// 藏起来——用户实拍的那个「Running ×2」正是此坑）
    #[tokio::test]
    async fn shell_calls_are_not_grouped() {
        let mut app = test_app().await;
        for (i, cmd) in ["cargo test --all", "cargo build"].iter().enumerate() {
            app.main.chat.push_entry(ChatEntry::ToolCard {
                id: format!("t{i}"),
                name: "shell_exec".into(),
                args_summary: cmd.to_string(),
                status: ToolCallStatus::Done,
                result: Some("ok".into()),
                summary: None,
                progress: None,
                started: std::time::Instant::now(),
            });
        }
        let joined = build_entries_lines(&app.main.chat, 0, 80)
            .lines
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!joined.contains("×2"), "shell 不该成组: {joined}");
        assert!(joined.contains("cargo test --all"), "{joined}");
        assert!(joined.contains("cargo build"), "{joined}");
    }

    #[tokio::test]
    async fn render_fills_tool_click_rows() {
        let mut app = test_app().await;
        app.main.chat.push_entry(ChatEntry::ToolCard {
            id: "t1".into(),
            name: "file_read".into(),
            args_summary: "a.md".into(),
            status: ToolCallStatus::Done,
            result: Some("  1\thello\n".into()),
            summary: None,
            progress: None,
            started: std::time::Instant::now(),
        });
        let backend = ratatui::backend::TestBackend::new(80, 30);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|f| render_in_area(f, &mut app, Rect::new(0, 0, 80, 24)))
            .unwrap();
        assert!(
            !app.main.chat.tool_click_rows.is_empty(),
            "真实渲染应填充 tool_click_rows"
        );
        let (row, idx) = app.main.chat.tool_click_rows[0];
        assert!(!app.main.chat.tool_expanded.contains(&idx), "初始应折叠");
        app.handle_tool_click(row);
        assert!(app.main.chat.tool_expanded.contains(&idx), "点击应展开");
    }

    #[tokio::test]
    async fn tool_fold_click_hits_title_and_summary() {
        let mut app = test_app().await;
        app.main.chat.push_entry(ChatEntry::ToolCard {
            id: "t1".into(),
            name: "file_read".into(),
            args_summary: "a.md".into(),
            status: ToolCallStatus::Done,
            result: Some("  1\thello\n  2\tworld\n".into()),
            summary: None,
            progress: None,
            started: std::time::Instant::now(),
        });
        let LogicalLines {
            lines: logical,
            tool_targets,
            ..
        } = build_entries_lines(&app.main.chat, app.tick_frame, 80);
        // 标题行 + 折叠摘要行都应登记为点击目标
        assert_eq!(
            tool_targets.len(),
            2,
            "标题行 + 摘要行都应可点击: {tool_targets:?}"
        );
        assert_eq!(tool_targets[0].1, 0);
        assert_eq!(tool_targets[1].1, 0);

        // 模拟 render_in_area 的 tool_click_rows 填充
        let (_visual, line_offsets) = layout::wrap_lines_with_offsets(&logical, 80);
        app.main.scroll.chat_area = Rect::new(0, 0, 80, 24);
        app.main.chat.tool_click_rows.clear();
        for (logical_idx, entry_idx) in &tool_targets {
            if let Some(&visual_row) = line_offsets.get(*logical_idx) {
                app.main
                    .chat
                    .tool_click_rows
                    .push((visual_row as u16, *entry_idx));
            }
        }
        assert_eq!(app.main.chat.tool_click_rows.len(), 2);

        assert!(!app.main.chat.tool_expanded.contains(&0), "默认折叠");
        // 点摘要行 → 展开
        let (summary_row, _) = app.main.chat.tool_click_rows[1];
        app.handle_tool_click(summary_row);
        assert!(app.main.chat.tool_expanded.contains(&0), "点摘要行应展开");
        // 点标题行 → 收起
        let (title_row, _) = app.main.chat.tool_click_rows[0];
        app.handle_tool_click(title_row);
        assert!(!app.main.chat.tool_expanded.contains(&0), "点标题行应收起");
    }

    #[tokio::test]
    async fn layout_cache_key_tracks_content_version() {
        let mut app = test_app().await;
        app.main
            .chat
            .push_entry(ChatEntry::SystemInfo { text: "hi".into() });
        let backend = ratatui::backend::TestBackend::new(80, 20);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|f| render_in_area(f, &mut app, Rect::new(0, 0, 80, 16)))
            .unwrap();
        // 渲染后缓存键存在且与当前状态一致（version/width 对得上）
        let cached = app
            .main
            .chat
            .layout
            .cache
            .key()
            .cloned()
            .expect("渲染后应有缓存键");
        assert_eq!(cached.version, app.main.chat.version);
        assert_eq!(cached.width, 80);
        // 内容变化（push / toggle）→ version 前进 → 缓存键过期（下帧重建）
        app.main.chat.push_entry(ChatEntry::SystemInfo {
            text: "again".into(),
        });
        assert_ne!(cached.version, app.main.chat.version);
    }

    #[tokio::test]
    async fn same_name_tools_collapse_into_group_row() {
        let mut app = test_app().await;
        for (i, file) in ["a.md", "b.md", "c.md"].iter().enumerate() {
            app.main.chat.push_entry(ChatEntry::ToolCard {
                id: format!("t{i}"),
                name: "file_read".into(),
                args_summary: file.to_string(),
                status: ToolCallStatus::Done,
                result: Some("  1\thello\n".into()),
                summary: None,
                progress: None,
                started: std::time::Instant::now(),
            });
        }
        // 默认折叠：一行组头（×3），唯一 target 指向组首
        let LogicalLines {
            lines,
            tool_targets,
            ..
        } = build_entries_lines(&app.main.chat, app.tick_frame, 80);
        let group_line = lines
            .iter()
            .find(|l| l.spans.iter().any(|s| s.content.contains("×3")))
            .expect("应渲染组行 ×3");
        assert!(
            group_line
                .spans
                .iter()
                .any(|s| s.content.contains("Read"))
        );
        assert_eq!(
            tool_targets.len(),
            1,
            "折叠时只有组行可点击: {tool_targets:?}"
        );
        assert_eq!(tool_targets[0].1, 0);

        // toggle 组 → 展开逐卡（组头 + 3 张卡各自的标题/摘要 target）
        app.main.chat.tool_groups_open.insert(0);
        let LogicalLines { tool_targets, .. } =
            build_entries_lines(&app.main.chat, app.tick_frame, 80);
        assert_eq!(
            tool_targets.len(),
            7,
            "组头 1 + 每卡 2（标题+摘要）: {tool_targets:?}"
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

    /// /compact 不得阻塞主循环：后台执行 + 结果回传 + 重复触发保护。
    /// 新会话无消息 → daemon 报「消息太少」→ 展示 compact 失败原因
    /// （回归：旧实现主循环同步 await LLM 摘要，画面冻结变白）。
    #[tokio::test]
    async fn compact_runs_in_background_and_reports_result() {
        let mut app = test_app().await;

        app.do_compact();
        assert!(app.compact_result_rx.is_some(), "后台任务应挂起结果通道");
        assert!(
            app.main.chat.entries.iter().any(|e| matches!(
                e,
                ChatEntry::SystemInfo { text } if text.contains("正在压缩")
            )),
            "应入列压缩中提示"
        );

        // 重复触发：不叠任务，提示已在后台
        app.do_compact();
        assert!(
            app.main.chat.entries.iter().any(|e| matches!(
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
            app.main.chat.entries.iter().any(|e| matches!(
                e,
                ChatEntry::Error { text } if text.starts_with("compact 失败")
            )),
            "压缩失败原因应展示（不再静默假成功）"
        );
    }
}
