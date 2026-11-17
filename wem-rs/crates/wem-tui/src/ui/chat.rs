//! 聊天区渲染 —— 对话条目、流式文本、工具卡片
//!
//! 渲染管线（逐块增量，长对话不再每帧全量重建）：
//! 1. ensure_blocks 按「块」（单个条目 / 一个同类工具组）维护渲染缓存：只有
//!    内容版本或展开态变了的块重建，其余整体复用（视觉行 + 点击目标）
//! 2. 流式段分「思考 + 正文」；正文的增量渲染见 ui::streaming（稳定前缀缓存 +
//!    未闭合围栏增量高亮）
//! 3. 各段/块取 [offset, offset+visible) 虚拟窗口拼行渲染（长对话只画可见行）
//! 4. 边缘指示、Jump to bottom 按钮、顶部吸附最近用户消息（对标 Claude Code）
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

use super::{layout, markdown, streaming, theme};
use crate::app::chat::{BlockKey, StreamingRender, VisualBlock, group_is_edit, tool_groups};
use crate::app::tool_display::{is_edit_tool, is_known, is_shell_tool};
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
/// entries 逐块缓存 → streaming 增量 → 虚拟窗口 + 滚动 / 吸附 pin / 跳底按钮
pub fn render_view(f: &mut Frame, view: &mut ChatView, tick: u32, chat_area: Rect) {
    let ChatView { chat, scroll } = view;
    scroll.chat_area = chat_area;
    let width = chat_area.width.max(1) as usize;
    let visible = chat_area.height.max(1) as usize;

    // ── ① entries 部分：逐块缓存 ──
    // 只有「内容或展开态变了的块」重建，其余整体复用（视觉行 + 点击目标）。
    // 滚动、空闲、纯打字时零 build 零 wrap——长对话卡顿的结构性根治。
    chat.refresh_running_tools();
    let has_running = chat.tools_running;
    ensure_blocks(chat, tick, width);

    // ── ② streaming 部分 ──
    // 思考段每帧现算（小）；正文分「稳定前缀」（缓存，见 StreamingRender）+ 可变尾部。
    let thinking_open = chat.thinking_open(ThinkingKey::Streaming);
    let stream_thinking: Vec<Line> = if chat.streaming_thinking.is_empty() {
        Vec::new()
    } else {
        streaming::thinking_lines(&chat.streaming_thinking, width, thinking_open)
    };
    let body_tail: Vec<Line> = if chat.streaming_text.is_empty() {
        Vec::new()
    } else {
        let st = chat.streaming.get_or_insert_with(|| StreamingRender {
            width,
            committed_len: 0,
            committed_visual: Vec::new(),
            fence: None,
        });
        streaming::update_body(st, &chat.streaming_text, width)
    };
    let body_committed: &[Line] = chat
        .streaming
        .as_ref()
        .map(|s| s.committed_visual.as_slice())
        .unwrap_or(&[]);

    // 各块的起始视觉行（前缀和）：块内相对行 + 起始 = 绝对视觉行
    let blocks = &chat.render.blocks;
    let mut starts: Vec<usize> = Vec::with_capacity(blocks.len() + 1);
    let mut acc = 0usize;
    for b in blocks {
        starts.push(acc);
        acc += b.visual.len();
    }
    let entries_len = acc;
    // 空行分隔：entities 与流式内容之间（条目块自己的空行只归属块首）。
    // 流式正文紧接最后一条助手条目时贴在一起，读起来像同一条消息没写完
    let stream_pad: Vec<Line> =
        if stream_needs_pad(entries_len, &stream_thinking, body_committed, &body_tail) {
            vec![Line::raw("")]
        } else {
            Vec::new()
        };
    let stream_start = entries_len + stream_pad.len();
    let total = stream_start + stream_thinking.len() + body_committed.len() + body_tail.len();

    // ── ③ 滚动偏移：auto_scroll 贴底；手动滚动 clamp 到 [0, max_scroll] ──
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

    // ── ④ 本帧点击目标（仅可见行）──
    // 块内目标已解析成相对视觉行；+ 块起始即绝对行，映射到终端行 chat_area.y + (绝对 − offset)
    let in_window = |vr: usize| vr >= offset && vr < offset + visible;
    let term_row = |vr: usize| chat_area.y + (vr - offset) as u16;
    chat.thinking_click_rows.clear();
    for (i, b) in blocks.iter().enumerate() {
        for (rel, key) in &b.thinking_targets {
            let vr = starts[i] + rel;
            if in_window(vr) {
                chat.thinking_click_rows.push((term_row(vr), *key));
            }
        }
    }
    // 流式 thinking 折叠行：它的首行就是 stream_thinking 的第 0 行
    if !stream_thinking.is_empty() && in_window(stream_start) {
        chat.thinking_click_rows
            .push((term_row(stream_start), ThinkingKey::Streaming));
    }
    chat.tool_click_rows.clear();
    for (i, b) in blocks.iter().enumerate() {
        for (rel, entry_idx) in &b.tool_targets {
            let vr = starts[i] + rel;
            if in_window(vr) {
                chat.tool_click_rows.push((term_row(vr), *entry_idx));
            }
        }
    }

    // ── ⑤ 虚拟窗口：各段取可见部分（只 clone 可见的几十行）──
    let mut segs: Vec<&[Line]> = Vec::with_capacity(blocks.len() + 3);
    segs.extend(blocks.iter().map(|b| b.visual.as_slice()));
    segs.push(&stream_pad);
    segs.push(&stream_thinking);
    segs.push(body_committed);
    segs.push(&body_tail);
    let shown = collect_window(&segs, offset, visible);
    let para = Paragraph::new(shown).block(Block::default());
    f.render_widget(para, chat_area);

    // spinner 字形按帧补丁：缓存里存的是构建那一帧的字形，这里用当前帧覆盖这些
    // 格子的字符（样式不动）。等于把「每帧都变的那一个字符」从块键里摘出来——
    // 运行中的工具卡不再让整块（乃至整份 entries）每帧重建
    if has_running {
        let glyph = super::text::spinner_char(tick);
        let buf = f.buffer_mut();
        for (i, b) in blocks.iter().enumerate() {
            for &rel in &b.spinner_rows {
                let vr = starts[i] + rel;
                if !in_window(vr) {
                    continue;
                }
                let y = term_row(vr);
                if let Some(cell) = buf.cell_mut((chat_area.x, y)) {
                    cell.set_symbol(glyph);
                }
            }
        }
    }

    // 最近输入动态吸附顶部：找到可视窗口下方最近一条用户消息做上下文锚点（对标
    // Claude Code）。该消息已进入可视区（>= offset）时不显示 pin。
    let mut pin: Option<(usize, &str)> = None;
    for (i, b) in blocks.iter().enumerate() {
        for (rel, entry_idx) in &b.user_targets {
            let vr = starts[i] + rel;
            if vr < offset + visible
                && let ChatEntry::UserMessage { text } = &chat.entries[*entry_idx]
                && pin.is_none_or(|(bv, _)| vr > bv)
            {
                pin = Some((vr, text.as_str()));
            }
        }
    }
    let pin_msg = pin.and_then(|(vr, text)| (vr < offset).then_some(text));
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
        // 动作按钮入乡随俗用中文——全中文界面里它是唯一的英文按钮
        let label = " ↓ 跳到最新 ";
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

/// 渲染单元：一个非工具条目，或一个探索组（组首 + 组员）。逐块缓存的粒度。
///
/// `lead_blank`：块首要不要空一行。空行归属「下一块的首行」而不是「上一块
/// 的尾巴」——块各自独立缓存，尾巴要靠「下一块是谁」才能决定的话，缓存键
/// 就得跟着邻居变。规则只有一条：**前后都是工具卡时不空行，其余情况空一行**
///（连续的读 / 搜 / 跑本来就是一件事的步骤，中间的空行只是把屏占满）
struct Region {
    start: usize,
    len: usize,
    lead_blank: bool,
}

/// 把 entries 切成渲染单元。探索组整组算一个单元（组首 + 组员）；其余条目各一个。
fn regions(entries: &[ChatEntry]) -> Vec<Region> {
    let groups = tool_groups(entries);
    let mut out = Vec::new();
    let is_tool = |i: Option<usize>| {
        i.and_then(|i| entries.get(i))
            .is_some_and(|e| matches!(e, ChatEntry::ToolCard { .. }))
    };
    let mut i = 0;
    while i < entries.len() {
        match groups.get(i).copied().flatten() {
            Some((start, len)) if start == i => {
                // 组本身就是一串工具卡：前一块也是工具卡时不空行
                out.push(Region {
                    start,
                    len,
                    lead_blank: i > 0 && !is_tool(i.checked_sub(1)),
                });
                i += len;
            }
            Some(_) => i += 1, // 组员（正常不会走到：组首已按 len 跳过）
            None => {
                out.push(Region {
                    start: i,
                    len: 1,
                    lead_blank: i > 0 && !(is_tool(Some(i)) && is_tool(i.checked_sub(1))),
                });
                i += 1;
            }
        }
    }
    out
}

/// 一个块的重建键：宽度 / 主题 / 全局展开 / 块内各条目版本 / 本块展开态 / 区间。
/// 键相同即复用整块。`open` 把「这块开不开」纳入键——点击展开只让这一块重建。
fn block_key(chat: &ChatState, region: &Region, width: usize) -> BlockKey {
    block_key_at(chat, region, width, secs_now())
}

/// `now` 可注入以便测试「随秒重建」的判定。
fn block_key_at(chat: &ChatState, region: &Region, width: usize, now: u64) -> BlockKey {
    let revs = (region.start..region.start + region.len)
        .map(|i| chat.entry_rev.get(i).copied().unwrap_or(0))
        .collect();
    let open = if region.len > 1 {
        chat.group_open(
            region.start,
            group_is_edit(&chat.entries, region.start, region.len),
        )
    } else {
        match chat.entries.get(region.start) {
            Some(ChatEntry::ToolCard { name, .. }) => chat.tool_open(region.start, name),
            Some(ChatEntry::AssistantText { .. }) => {
                chat.thinking_open(ThinkingKey::Entry(region.start))
            }
            _ => false,
        }
    };
    // 含运行中工具卡的块才带上秒级戳（耗时文本一秒一变）；其余恒 0，不因此重建
    let animating = chat.entries[region.start..region.start + region.len]
        .iter()
        .any(|e| {
            matches!(
                e,
                ChatEntry::ToolCard {
                    status: ToolCallStatus::Running,
                    ..
                }
            )
        });
    BlockKey {
        width,
        theme: theme::current_name_static(),
        all_expanded: chat.all_expanded,
        revs,
        open,
        span: (region.start, region.len),
        secs: if animating { now } else { 0 },
        lead_blank: region.lead_blank,
    }
}

/// 进程启动以来的秒数（单调时钟）：运行中工具卡耗时文本的重建节拍用它——
/// SystemTime 会被对时/夏令时拨动，Instant 不会
fn secs_now() -> u64 {
    static BASE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    BASE.get_or_init(std::time::Instant::now)
        .elapsed()
        .as_secs()
}

/// 逐块维护 entries 的渲染缓存：键变了的块重建，其余整体复用。渲染帧开头调一次。
fn ensure_blocks(chat: &mut ChatState, tick: u32, width: usize) {
    let regions = regions(&chat.entries);
    if chat.render.blocks.len() != regions.len() {
        chat.render
            .blocks
            .resize_with(regions.len(), VisualBlock::default);
    }
    for (i, region) in regions.iter().enumerate() {
        let key = block_key(chat, region, width);
        if chat.render.blocks[i].key != key {
            let mut b = build_block(chat, tick, width, region);
            b.key = key;
            chat.render.blocks[i] = b;
        }
    }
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

/// 构建一个块的视觉行 + 点击目标（目标已解析成「块内相对视觉行」）。
/// 一个块 = 单个条目，或一个同类工具组。markdown 在已知宽度下预渲染，
/// layout::wrap 仅做安全网再折行。
/// 一个块的**逻辑行**（未 wrap）与其点击目标：(逻辑行号, entry 索引)。
#[derive(Default)]
struct LogicalLines {
    lines: Vec<Line<'static>>,
    thinking_targets: Vec<LineTarget>,
    tool_targets: Vec<LineTarget>,
    user_targets: Vec<LineTarget>,
    spinner_rows: Vec<usize>,
}

/// 构建一个块：单条目或一个同类工具组。目标登记的是**逻辑行号**。
fn block_logical(chat: &ChatState, tick: u32, width: usize, region: &Region) -> LogicalLines {
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut thinking_targets: Vec<LineTarget> = Vec::new();
    let mut tool_targets: Vec<LineTarget> = Vec::new();
    let mut user_targets: Vec<LineTarget> = Vec::new();
    let mut spinner_rows: Vec<usize> = Vec::new();

    // 块间空行（归属本块首行，见 Region::lead_blank）
    if region.lead_blank {
        lines.push(Line::raw(""));
    }

    if region.len > 1 {
        // 探索组：组行 + 条目列表（折叠态）/ 逐卡明细（展开态）。
        // 分组展开判据与点击翻转同源
        let open = chat.group_open(
            region.start,
            group_is_edit(&chat.entries, region.start, region.len),
        );
        tool_targets.push((lines.len(), region.start));
        line_sink(&mut lines, &mut tool_targets, &mut spinner_rows).group_header(
            chat,
            tick,
            region.start,
            region.len,
            open,
        );
        if open {
            for i in region.start..region.start + region.len {
                line_sink(&mut lines, &mut tool_targets, &mut spinner_rows).tool_card(
                    chat,
                    tick,
                    width,
                    i,
                    &chat.entries[i],
                );
            }
        } else {
            // 折叠态就把「做了什么」列出来：折叠只该省结果，不该省动作
            explore_items(&mut lines, chat, region.start, region.len, width);
        }
    } else {
        let idx = region.start;
        match &chat.entries[idx] {
            ChatEntry::UserMessage { text } => {
                push_user_message(&mut lines, &mut user_targets, idx, text, width);
            }
            ChatEntry::AssistantText {
                text,
                thinking,
                parsed,
            } => push_assistant(
                &mut lines,
                &mut thinking_targets,
                chat,
                idx,
                text,
                thinking.as_deref(),
                parsed,
                width,
            ),
            ChatEntry::SubAgentCard { .. } => push_sub_agent(&mut lines, &chat.entries[idx]),
            ChatEntry::SystemInfo { text } => {
                // ── 前缀弱化（分隔线角色），内容与正文同列
                let style = Style::default().fg(theme::subtle());
                lines.extend(multiline_prefixed(text, "── ", style, style));
            }
            ChatEntry::Error { text } => {
                let text_style = Style::default().fg(theme::error());
                let prefix_style = text_style.add_modifier(Modifier::BOLD);
                lines.extend(multiline_prefixed(text, "! ", prefix_style, text_style));
            }
            ChatEntry::ToolCard { .. } => {
                line_sink(&mut lines, &mut tool_targets, &mut spinner_rows).tool_card(
                    chat,
                    tick,
                    width,
                    idx,
                    &chat.entries[idx],
                );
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

/// 由逻辑行产物折成视觉行，并把「逻辑行号」映射成「块内相对视觉行号」——
/// 这是入缓存（VisualBlock）的形态。
fn build_block(chat: &ChatState, tick: u32, width: usize, region: &Region) -> VisualBlock {
    let lb = block_logical(chat, tick, width, region);
    let (visual, offsets) = layout::wrap_lines_with_offsets(&lb.lines, width);
    let map = |li: usize| offsets.get(li).copied().unwrap_or(0);
    VisualBlock {
        key: BlockKey::default(),
        visual,
        thinking_targets: lb
            .thinking_targets
            .into_iter()
            .map(|(li, ei)| (map(li), ThinkingKey::Entry(ei)))
            .collect(),
        tool_targets: lb
            .tool_targets
            .into_iter()
            .map(|(li, ei)| (map(li), ei))
            .collect(),
        user_targets: lb
            .user_targets
            .into_iter()
            .map(|(li, ei)| (map(li), ei))
            .collect(),
        spinner_rows: lb.spinner_rows.into_iter().map(map).collect(),
    }
}

/// 测试用：把整段 entries 折成逻辑行 + 绝对逻辑行目标（旧接口形态，便于既有
/// 断言复用）。生产路径走 ensure_blocks（逐块 + 视觉行）。
#[cfg(test)]
fn build_entries_lines(chat: &ChatState, tick: u32, width: usize) -> LogicalLines {
    let mut out = LogicalLines::default();
    for region in regions(&chat.entries) {
        let base = out.lines.len();
        let b = block_logical(chat, tick, width, &region);
        out.lines.extend(b.lines);
        out.thinking_targets
            .extend(b.thinking_targets.into_iter().map(|(li, e)| (base + li, e)));
        out.tool_targets
            .extend(b.tool_targets.into_iter().map(|(li, e)| (base + li, e)));
        out.user_targets
            .extend(b.user_targets.into_iter().map(|(li, e)| (base + li, e)));
        out.spinner_rows
            .extend(b.spinner_rows.into_iter().map(|r| base + r));
    }
    out
}

/// 用户消息：❯ 提示符 + 首行文本同行、续行缩进 2，整块暗背景铺满整行
/// （只盖文本长度会显成一条短色块，不成「块」）。首行登记为吸附 pin 目标。
fn push_user_message(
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
        super::text::fill_bg(&mut l, width, theme::user_msg_bg());
        lines.push(l);
    }
    if first {
        // 空消息：仅 ❯
        lines.push(Line::from(vec![Span::styled("❯ ", prompt_style)]));
    }
}

/// 助手消息：已完成 thinking（默认折叠摘要，点击展开）+ markdown 正文（● gutter）。
#[allow(clippy::too_many_arguments)]
fn push_assistant(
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
    let mut md = markdown::render_parsed(parsed_md, (width.saturating_sub(2)).max(20) as u16);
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
/// ├─ 摘要 + 最近动作；落定 └─ 摘要 + 结果与历时
fn push_sub_agent(lines: &mut Vec<Line<'static>>, entry: &ChatEntry) {
    let ChatEntry::SubAgentCard {
        summary,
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
}

/// 完整视觉行（任意对话视图的选区文本提取源；跨窗口选中也能完整复制）。
/// 复制是低频操作，现场重建一次全量——段序与渲染时一致：
/// entries → 思考段 → 正文稳定前缀 → 正文尾部
pub fn full_visual_of(chat: &mut ChatState, tick: u32, width: usize) -> Vec<Line<'static>> {
    let width = width.max(1);
    ensure_blocks(chat, tick, width);
    let mut visual: Vec<Line<'static>> = Vec::new();
    for b in &chat.render.blocks {
        visual.extend(b.visual.iter().cloned());
    }
    let entries_len = visual.len();
    // 思考段（生成中）
    let thinking: Vec<Line<'static>> = if chat.streaming_thinking.is_empty() {
        Vec::new()
    } else {
        let open = chat.thinking_open(ThinkingKey::Streaming);
        streaming::thinking_lines(&chat.streaming_thinking, width, open)
    };
    // 正文（稳定前缀 + 可变尾部）
    let (committed, tail): (Vec<Line<'static>>, Vec<Line<'static>>) =
        if chat.streaming_text.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            let st = chat.streaming.get_or_insert_with(|| StreamingRender {
                width,
                committed_len: 0,
                committed_visual: Vec::new(),
                fence: None,
            });
            let tail = streaming::update_body(st, &chat.streaming_text, width);
            (st.committed_visual.clone(), tail)
        };
    // 与 render_view 同一判据：条目与流式内容之间要有空行分隔
    if stream_needs_pad(entries_len, &thinking, &committed, &tail) {
        visual.push(Line::raw(""));
    }
    visual.extend(thinking);
    visual.extend(committed);
    visual.extend(tail);
    visual
}

/// 条目与流式内容之间是否需要一行空行分隔（render_view 与 full_visual_of
/// 共用同一判据——复制文本按视觉行取值，少一行整段错位）
fn stream_needs_pad(
    entries_len: usize,
    thinking: &[Line],
    committed: &[Line],
    tail: &[Line],
) -> bool {
    entries_len > 0 && !(thinking.is_empty() && committed.is_empty() && tail.is_empty())
}

// ─── 工具卡渲染（单卡 + 探索组）────────────────────────────────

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
/// 「… +N 行」提示；Ctrl+O（展开全部）不设上限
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

/// 探索组的条目列表（折叠态）：一行一个动作，同一动作的多次调用合并去重——
/// 连着读三个文件写成 `Read a.rs, b.rs, c.rs`，而不是三行。
///
/// 折叠只该省「结果」，不该省「做了什么」：此前折叠态只有一行 `Read ×3`，
/// 谁也看不出读了哪三个文件，于是没人敢折，只能一直摊开占屏。
/// 说法（Read / Searching）与时态跟组头同源，取工具展示表的动词
fn explore_items(
    lines: &mut Vec<Line<'static>>,
    chat: &ChatState,
    start: usize,
    len: usize,
    width: usize,
) {
    // 相邻的同说法调用并成一条：(说法, 去重后的参数列表)
    let mut items: Vec<(String, Vec<String>)> = Vec::new();
    for e in &chat.entries[start..start + len] {
        let ChatEntry::ToolCard {
            name,
            args_summary,
            status,
            ..
        } = e
        else {
            continue;
        };
        let verb = crate::app::tool_display::tool_verb_for(name, status.clone());
        // 表外工具动词是通用值（Read / Ran 之外只剩「Running」），补上工具名
        let label = if is_known(name) {
            verb.to_string()
        } else {
            format!("{verb} {name}")
        };
        let arg = args_summary.trim();
        match items.last_mut() {
            Some((last, args)) if *last == label => {
                if !arg.is_empty() && !args.iter().any(|a| a == arg) {
                    args.push(arg.to_string());
                }
            }
            _ => items.push((
                label,
                if arg.is_empty() {
                    Vec::new()
                } else {
                    vec![arg.to_string()]
                },
            )),
        }
    }
    let style = Style::default().fg(theme::subtle());
    for (i, (label, args)) in items.iter().enumerate() {
        let text = if args.is_empty() {
            label.clone()
        } else {
            format!("{label} {}", args.join(", "))
        };
        // 首条挂 `  └ `（树形收口），其余与续行同列
        push_prefixed(lines, &text, style, width, i == 0, "  └ ");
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
    /// 探索组的组行：状态点 + ▸/▾ + Explored ×N（+ 失败数 / 进行中耗时）。
    /// 点击组行 toggle 整组（target 在调用处登记）
    ///
    /// 组头只说「探索了 N 下」，不说读了什么——做了什么由下面的条目行逐条
    /// 交代（见 explore_items）。组内混着读 / 搜 / 列，点名某个工具名反而是
    /// 以偏概全
    fn group_header(&mut self, chat: &ChatState, tick: u32, start: usize, len: usize, open: bool) {
        let LineSink {
            lines,
            spinner_rows,
            ..
        } = self;
        let mut running = false;
        let mut errors = 0u32;
        for e in &chat.entries[start..start + len] {
            if let ChatEntry::ToolCard { status, .. } = e {
                match status {
                    ToolCallStatus::Running => running = true,
                    ToolCallStatus::Error => errors += 1,
                    ToolCallStatus::Done => {}
                }
            }
        }
        let (dot, color) = if running {
            (super::text::spinner_char(tick).to_string(), theme::accent())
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
        let verb = if running { "Exploring" } else { "Explored" };
        let head = format!("{arrow} {verb} ×{len}");
        let mut spans = vec![
            Span::styled(format!("{dot} "), dot_style),
            Span::styled(head, name_style),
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
                // 用 · 分隔（与耗时、标题的分隔节奏一致），不再突兀地空两格
                format!(" · ✗{errors}"),
                Style::default().fg(theme::error()),
            ));
        }
        if running {
            spinner_rows.push(lines.len());
        }
        lines.push(Line::from(spans));
    }

    /// 单张工具卡：标题行（状态点 + 动词 + 摘要/参数；shell 卡再带命令）+
    /// 结果区（折叠 = 单行摘要；展开 = diff 着色或前几行，超出收进「… +N 行」）。
    /// 卡尾不留空行：连续两张工具卡之间不空行（见 Region::lead_blank）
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
        // 一起标红；运行中 spinner + 耗时）。运行中一律 accent——与单元条
        // status_glyph、观察视图标题同一个色号，「运行中」全屏一个说法
        let (dot, dot_color, name_color) = match status {
            ToolCallStatus::Running => (
                super::text::spinner_char(tick).to_string(),
                theme::accent(),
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
        // 折叠状态与「能不能点」：运行中由实时过程状态默认展开；完成后回到
        // 折叠摘要。编辑类工具在非实时状态下默认展开。
        let has_result = result.is_some();
        let running = matches!(status, ToolCallStatus::Running);
        let expanded = chat.tool_open(entry_idx, name);
        let can_toggle = has_result || running;
        // 标题行可点击 toggle 折叠（运行中或已有结果均可记录点击目标）
        if can_toggle {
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
        let toggle = if !can_toggle {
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
        let is_shell = is_shell_tool(name);
        let verb = crate::app::tool_display::tool_verb_for(name, status.clone());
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
        // 表外工具：动词是通用值（Running/Ran），题头补工具名——
        // 否则整行看不出是哪个工具（web_search / task_* / document_* 曾如此）
        if !is_known(name) {
            title_spans.push(Span::styled(
                format!(" {name}"),
                Style::default().fg(name_color),
            ));
        }
        // shell 卡：标题 = 动词 + 模型给的一句话说明，命令紧随其后写在**同一行**
        //（`● Ran 跑一遍测试 · cargo test`）——放不下才另起 `  $ 命令` 行。
        // 命令永远当场可见（运行中也看得见在跑什么），且不再固定白占一行
        let cmd_inline = is_shell
            && !args_summary.is_empty()
            && title_spans.iter().map(Span::width).sum::<usize>()
                + elapsed_span.width()
                + 3
                + UnicodeWidthStr::width(args_summary.as_str())
                <= width;
        if is_shell {
            // 动词后跟摘要（模型给的一句话说明最人类可读）
            if !card_summary.is_empty() {
                title_spans.push(Span::styled(
                    format!(" {card_summary}"),
                    Style::default().fg(name_color),
                ));
            }
            if cmd_inline {
                title_spans.push(Span::styled(
                    format!(" · {args_summary}"),
                    Style::default().fg(theme::text()),
                ));
            }
        } else if !args_summary.is_empty() {
            // 参数按标题行剩余宽度截断：整行不换行，续行不掉到第 1 列
            let args_budget = width
                .saturating_sub(2 + 2 + UnicodeWidthStr::width(verb) + elapsed_span.width() + 3)
                .max(8);
            title_spans.push(Span::styled(
                format!(
                    " ({})",
                    super::text::truncate_path(args_summary, args_budget)
                ),
                Style::default().fg(theme::subtle()),
            ));
        }
        title_spans.push(elapsed_span);
        if matches!(status, ToolCallStatus::Running) {
            spinner_rows.push(lines.len());
        }
        lines.push(Line::from(title_spans));
        if running && expanded && !is_shell && !args_summary.is_empty() {
            push_result_line(
                lines,
                args_summary,
                Style::default().fg(theme::subtle()),
                width,
                true,
            );
        }
        // 执行中的进度行（ToolProgress 事件；仅 Running 态显示）
        if matches!(status, ToolCallStatus::Running)
            && let Some(p) = progress
        {
            lines.push(Line::from(vec![
                Span::styled("  · ", Style::default().fg(theme::subtle())),
                Span::styled(
                    super::text::truncate_width(p, 80),
                    Style::default().fg(theme::subtle()),
                ),
            ]));
        }
        // 命令放不进标题时另起 `  $ <命令>` 行。与标题行同为一处开合入口
        //（有结果时点击它也能展开/收起）
        if let Some(cmd) = (is_shell && !cmd_inline)
            .then_some(args_summary.as_str())
            .filter(|c| !c.is_empty())
        {
            if can_toggle {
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
                // 把整屏对话顶走，是这个视图此前最烦人的地方。现在统一：单卡最多
                // 铺 EXPANDED_MAX_ROWS 行，Ctrl+O 不设限。截的是头尾各半：
                // 只保头部会把结论（测试失败在最后几行、错误在行尾）永远藏掉，
                // 展开态的意义就是「看到结论」
                let res_style = match status {
                    ToolCallStatus::Error => Style::default().fg(theme::error()),
                    _ => Style::default().fg(theme::subtle()),
                };
                // 编辑类工具做 diff 着色（统计行 + unified diff）
                let body = strip_patch_banner(name, clean);
                let is_diff = is_edit_tool(name) && body.lines().count() >= 2;
                let mut prepared: Vec<(String, Style)> = body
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
                // 头部预算 + 尾部预算（全展开时光头无尾、不设限）
                let (head_top, tail_top) = if chat.all_expanded {
                    (usize::MAX, 0usize)
                } else {
                    (EXPANDED_MAX_ROWS / 2, EXPANDED_MAX_ROWS / 2)
                };
                let mut head_budget = head_top;
                let mut head_shown = 0usize;
                for (text, style) in &prepared {
                    // 多切一段用来判断「这一行放不放得下」
                    let cap = if chat.all_expanded {
                        2000
                    } else {
                        head_budget.min(EXPANDED_MAX_ROWS).saturating_add(1)
                    };
                    if cap == 0 {
                        break;
                    }
                    let chunks = super::text::split_width(text, chunk_w, cap);
                    if chunks.len() > head_budget {
                        break;
                    }
                    head_budget -= chunks.len();
                    if chunks.is_empty() {
                        push_result_line(lines, "", *style, width, true);
                    }
                    for (i, chunk) in chunks.iter().enumerate() {
                        push_result_line(lines, chunk, *style, width, i == 0);
                    }
                    head_shown += 1;
                }
                // 尾部：从末尾往前铺，止于头部已铺到的行——中段行只留计数提示
                let mut tail_budget = tail_top;
                let mut tail_start = prepared.len();
                while tail_start > head_shown && tail_budget > 0 {
                    let (text, _) = &prepared[tail_start - 1];
                    let chunks = super::text::split_width(text, chunk_w, tail_budget);
                    // 空行也占一行预算（否则尾部遇到空行就断，最后几行常是
                    // 空行分隔的结果统计会被整段丢弃）
                    let rows = chunks.len().max(1);
                    if rows > tail_budget {
                        break;
                    }
                    tail_budget -= rows;
                    tail_start -= 1;
                }
                if head_shown < tail_start {
                    let hidden = tail_start - head_shown;
                    lines.push(Line::from(vec![
                        Span::styled("  ⎿ ", Style::default().fg(theme::subtle())),
                        Span::styled(
                            format!("… +{hidden} 行（⌃O 展开）"),
                            Style::default().fg(theme::inactive()),
                        ),
                    ]));
                }
                // 尾部行（从 tail_start 到末尾，正序铺）
                for (text, style) in &prepared[tail_start..] {
                    let chunks = super::text::split_width(text, chunk_w, 2000);
                    if chunks.is_empty() {
                        push_result_line(lines, "", *style, width, true);
                    }
                    for (i, chunk) in chunks.iter().enumerate() {
                        push_result_line(lines, chunk, *style, width, i == 0);
                    }
                }
            }
        }
    }
}

/// 裁掉 apply_patch 结果里的总括行（「All N file(s) updated successfully.」）：
/// 逐文件行已经说了每处改了什么，这行只对模型有意义，对人类读者是纯噪声。
/// 失败形态（「N succeeded, M failed.」）保留——那是信号不是噪声
fn strip_patch_banner<'a>(name: &str, clean: &'a str) -> &'a str {
    if name != "apply_patch" {
        return clean;
    }
    let Some(rest) = clean.strip_prefix("All ") else {
        return clean;
    };
    let Some((count, tail)) = rest.split_once(" file(s) updated successfully.\n") else {
        return clean;
    };
    if !count.is_empty() && count.chars().all(|c| c.is_ascii_digit()) {
        tail
    } else {
        clean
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
        // 命令输出（测试 / 构建 / 日志）的结论在尾部：test result / error / 退出前
        // 最后一行。取首行（命令回显、进度开头）等于摘要永远答非所问
        n if is_shell_tool(n) => res
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim()
            .chars()
            .take(40)
            .collect(),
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
        // 命令输出取尾部非空行：结论（test result / error）在最后
        assert_eq!(
            tool_summary("shell_exec", "running 328 tests\n...\n\ntest result: ok. 328 passed\n"),
            "test result: ok. 328 passed"
        );
    }

    /// 展开体：apply_patch 的「All N file(s)…」总括行裁掉（逐文件行已说明），
    /// 失败形态保留（那是要模型/用户看到的信号）
    #[test]
    fn patch_banner_hidden_but_failure_kept() {
        let ok = "All 1 file(s) updated successfully.\nrun.rs — Applied 1 hunk(s) (+3 −1)";
        assert_eq!(
            strip_patch_banner("apply_patch", ok),
            "run.rs — Applied 1 hunk(s) (+3 −1)"
        );
        let fail = "1 succeeded, 1 failed.\nrun.rs — Failed to write";
        assert_eq!(strip_patch_banner("apply_patch", fail), fail);
        assert_eq!(strip_patch_banner("file_read", ok), ok, "非补丁工具不裁");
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

    /// 流式正文的增量渲染（稳定前缀分块缓存 + 可变尾部）必须与「整段现算」
    /// 逐行一致——缓存命中与否只该影响耗时，不该影响画面。
    #[tokio::test]
    async fn streaming_body_matches_whole_render() {
        let mut app = test_app().await;
        app.main.chat.streaming_text = "开头一段。

```rust
let a = 1;
```

第二段还在写"
            .into();
        let width = 60usize;

        // 参照：整段一次性渲染（gutter + wrap）
        let the_w = (width - 2).max(20) as u16;
        let mut md =
            markdown::render_parsed(&markdown::parse(&app.main.chat.streaming_text), the_w);
        streaming::apply_gutter(&mut md, true);
        let mut want = layout::wrap_lines_with_offsets(&md, width).0;
        want.push(Line::from(Span::styled(
            "  ▍",
            Style::default().fg(theme::accent()),
        )));

        let got = full_visual_of(&mut app.main.chat, app.tick_frame, width);
        assert_eq!(got.len(), want.len(), "行数不一致（分段拼接漏行/多行）");
        for (i, (g, w)) in got.iter().zip(want.iter()).enumerate() {
            assert_eq!(g.to_string(), w.to_string(), "第 {i} 行不一致");
        }
    }

    /// 生成中的 thinking 默认折叠成一行（开头摘要 + 行数），点击展开全文——
    /// 与落定后的形态同一套（streaming::collapsed/expanded），落定瞬间不跳变
    #[test]
    fn streaming_thinking_folds_to_one_line_until_expanded() {
        let mut chat = ChatState::new();
        let head_text = "头".repeat(60);
        chat.streaming_thinking = format!("{head_text}\n真正的结尾在此 END");
        let rows = |c: &ChatState| -> Vec<String> {
            let open = c.thinking_open(ThinkingKey::Streaming);
            streaming::thinking_lines(&c.streaming_thinking, 80, open)
                .iter()
                .map(|l| l.to_string())
                .collect()
        };
        let collapsed = rows(&mut chat);
        assert_eq!(collapsed.len(), 2, "折叠态：一行 Thinking + 一行空行");
        assert!(collapsed[0].contains("Thinking…"), "{:?}", collapsed[0]);
        assert!(
            collapsed[0].contains("头头头"),
            "开头摘要：{:?}",
            collapsed[0]
        );
        assert!(
            collapsed[0].chars().count() <= 80,
            "单行内容按宽截断，不换行：{:?}",
            collapsed[0]
        );

        chat.toggle_thinking(ThinkingKey::Streaming);
        let expanded = rows(&chat);
        assert!(expanded.len() > 2, "展开后逐行铺开：{expanded:?}");
        // 全文按宽折行，逐行比对会漏——拼接后应含首行原文
        assert!(expanded.concat().contains(&head_text), "展开应含首行全文");
    }

    /// 展开态：单卡最多铺 EXPANDED_MAX_ROWS 行，其余收进「还有 N 行」——
    /// 几百行的读取结果不该把整屏对话顶走；Ctrl+O（展开全部）则一行不少。
    /// 截断保留头尾各半：结论（测试失败、错误行）在尾部，只保头部等于永远
    /// 看不到结论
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
            capped.iter().any(|l| l.contains('+') && l.contains('行')),
            "要说明还剩多少行（… +N 行）: {capped:?}"
        );
        // 头尾各半：首行与末行都在（末行是结论所在）
        assert!(
            capped.iter().any(|l| l.contains("行 1")),
            "头部要保留: {capped:?}"
        );
        assert!(
            capped.iter().any(|l| l.contains("行 100")),
            "尾部要保留（结论在尾部）: {capped:?}"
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

    /// shell 卡：标题 = 模型给的人类可读摘要（`完成：…`）+ 命令同行（`· 命令`）；
    /// 展开 = 标题 + 完整输出。摘要是「为什么跑」，命令是「跑了什么」，一行给全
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
        // 标题 = 摘要 + 命令（shell 卡工具名冗余，不出现）
        assert!(
            folded[0].contains("完成：跑一遍测试"),
            "标题应是摘要: {folded:?}"
        );
        assert!(
            !folded[0].contains("shell_exec"),
            "shell 标题不该出现工具名: {folded:?}"
        );
        assert!(
            folded[0].contains("cargo test --all"),
            "命令放得下就与标题同行，不再固定白占一行: {folded:?}"
        );
        assert!(
            !folded.iter().any(|l| l.contains("test result")),
            "折叠态不铺输出: {folded:?}"
        );

        // 展开：标题 + 完整输出
        app.main.chat.tool_expanded.insert(0);
        let expanded = rows(&app.main.chat);
        assert!(expanded.iter().any(|l| l.contains("完成：跑一遍测试")));
        assert!(expanded.iter().any(|l| l.contains("cargo test --all")));
        assert!(
            expanded.iter().any(|l| l.contains("test result")),
            "展开含完整输出: {expanded:?}"
        );
    }

    /// 运行中的 shell 卡：标题是动词 `Running` + 摘要 + 命令，**命令当场可见**
    ///——此前只给一个光秃秃的动词，看不出在跑什么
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
        assert!(
            lines[0].contains("Running"),
            "运行中 shell 标题是动词 Running: {lines:?}"
        );
        assert!(
            lines[0].contains("跑一遍测试"),
            "运行中就要显示摘要（description）: {lines:?}"
        );
        assert!(
            lines[0].contains("cargo test --all"),
            "运行中也要看得见命令（与标题同行）: {lines:?}"
        );
    }

    /// ToolCallBegin 把模型的一句话说明（description 参数）种进卡的 summary——
    /// 运行中即可显示；完成后由 ToolCallEnd 的「完成：…」覆盖
    #[tokio::test]
    async fn tool_begin_seeds_summary_from_description() {
        let mut app = test_app().await;
        app.main
            .chat
            .apply_event(&wem_protocol::event::AgentEvent::ToolCallBegin {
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

    /// 完成态 shell 卡可点击开合：标题行是开合入口；命令放不进标题、另起
    /// `$ 命令` 行时，那行也是入口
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
        assert_eq!(tool_targets.len(), 1, "命令已并入标题，只剩标题一个入口");
        // 点击 → 展开（toggle 走同一份判据）
        app.main.chat.toggle_tool(0, "shell_exec");
        assert!(app.main.chat.tool_open(0, "shell_exec"), "点击后应展开");

        // 长命令放不进标题 → 另起 `$ 命令` 行，两个入口
        let mut wide = test_app().await;
        wide.main.chat.push_entry(ChatEntry::ToolCard {
            id: "t2".into(),
            name: "shell_exec".into(),
            args_summary: "cargo test --all -- --nocapture --test-threads=1".into(),
            status: ToolCallStatus::Done,
            result: Some("ok".into()),
            summary: None,
            progress: None,
            started: std::time::Instant::now(),
        });
        let LogicalLines {
            lines,
            tool_targets,
            ..
        } = build_entries_lines(&wide.main.chat, 0, 40);
        assert_eq!(
            tool_targets.len(),
            2,
            "长命令另起 `$ 命令` 行，与标题同为入口: {tool_targets:?}"
        );
        assert!(
            lines.iter().any(|l| l.to_string().contains("$ cargo test")),
            "长命令应另起 `$ 命令` 行"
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
    async fn block_cache_key_tracks_content_version() {
        let mut app = test_app().await;
        app.main.chat.push_entry(ChatEntry::ToolCard {
            id: "t1".into(),
            name: "shell_exec".into(),
            args_summary: "cargo test".into(),
            status: ToolCallStatus::Running,
            result: None,
            summary: None,
            progress: None,
            started: std::time::Instant::now(),
        });
        let backend = ratatui::backend::TestBackend::new(80, 20);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal
            .draw(|f| render_in_area(f, &mut app, Rect::new(0, 0, 80, 16)))
            .unwrap();
        // 渲染后应有块缓存：一个条目 → 一个块，键的宽度/区间与当前状态一致
        assert_eq!(app.main.chat.render.blocks.len(), 1, "一个条目 → 一个块");
        let cached = app.main.chat.render.blocks[0].key.clone();
        assert_eq!(cached.width, 80);
        assert_eq!(cached.span, (0, 1));
        // 无变化重绘：键不变（整块复用）
        terminal
            .draw(|f| render_in_area(f, &mut app, Rect::new(0, 0, 80, 16)))
            .unwrap();
        assert_eq!(app.main.chat.render.blocks[0].key, cached, "无变化应复用块");
        // 条目就地变更（进度行）→ 版本前进 → 块键过期（下帧重建）
        app.main.chat.set_tool_progress("t1", "编译中".into());
        terminal
            .draw(|f| render_in_area(f, &mut app, Rect::new(0, 0, 80, 16)))
            .unwrap();
        assert_ne!(
            app.main.chat.render.blocks[0].key, cached,
            "条目就地变更 → 块键变"
        );
    }

    /// 运行中的工具卡：块键含秒级戳（卡上耗时文本一秒一变，需每秒重建该块）；
    /// 静态块恒 0，不随秒变——否则整份对话会被无关的时间戳拖着重建
    #[tokio::test]
    async fn running_tool_block_rebuilds_each_second() {
        let mut app = test_app().await;
        app.main.chat.push_entry(ChatEntry::ToolCard {
            id: "t1".into(),
            name: "shell_exec".into(),
            args_summary: "cargo test".into(),
            status: ToolCallStatus::Running,
            result: None,
            summary: None,
            progress: None,
            started: std::time::Instant::now(),
        });
        app.main.chat.push_entry(ChatEntry::SystemInfo {
            text: "note".into(),
        });
        let running = Region {
            start: 0,
            len: 1,
            lead_blank: false,
        };
        let stat = Region {
            start: 1,
            len: 1,
            lead_blank: true,
        };
        assert_ne!(
            block_key_at(&app.main.chat, &running, 80, 1),
            block_key_at(&app.main.chat, &running, 80, 2),
            "运行中块随秒重建"
        );
        assert_eq!(
            block_key_at(&app.main.chat, &stat, 80, 1),
            block_key_at(&app.main.chat, &stat, 80, 2),
            "静态块不随秒变"
        );
    }

    /// 探索组折叠态：一行组头 + 条目列表。**折叠只省结果，不省做了什么**——
    /// 此前折叠态只有 `Read ×3`，看不出读了哪三个文件，于是没人敢折
    #[tokio::test]
    async fn explore_group_lists_items_when_collapsed() {
        let mut app = test_app().await;
        for (i, (name, arg)) in [
            ("file_read", "a.md"),
            ("file_read", "b.md"),
            ("grep", "tool_group_at"),
        ]
        .iter()
        .enumerate()
        {
            app.main.chat.push_entry(ChatEntry::ToolCard {
                id: format!("t{i}"),
                name: name.to_string(),
                args_summary: arg.to_string(),
                status: ToolCallStatus::Done,
                result: Some("  1\thello\n".into()),
                summary: None,
                progress: None,
                started: std::time::Instant::now(),
            });
        }
        // 默认折叠：组头 ×3 + 两条条目（读合成一行，搜另起一行）
        let LogicalLines {
            lines,
            tool_targets,
            ..
        } = build_entries_lines(&app.main.chat, app.tick_frame, 80);
        let rows: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        let group_row = rows.iter().position(|l| l.contains("×3")).expect("组行");
        assert!(
            rows[group_row].contains("Explored"),
            "组头只说探索了几次，不点名单个工具: {rows:?}"
        );
        assert!(
            rows[group_row + 1].contains("Read a.md, b.md"),
            "同名调用合并成一行、参数去重: {rows:?}"
        );
        assert!(
            rows[group_row + 2].contains("Searched tool_group_at"),
            "换个动作另起一行: {rows:?}"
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

    /// 块间空行：相邻工具卡之间不空行（连续的读 / 搜 / 跑是一件事的步骤），
    /// 工具卡与消息之间空一行。空行归属后一块的首行，块各自独立缓存
    #[tokio::test]
    async fn tool_blocks_hug_each_other_but_message_blocks_keep_a_blank() {
        let mut app = test_app().await;
        for (i, cmd) in ["cargo build", "cargo test"].iter().enumerate() {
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
        app.main.chat.push_entry(ChatEntry::UserMessage {
            text: "接着说".into(),
        });
        let rows: Vec<String> = build_entries_lines(&app.main.chat, app.tick_frame, 80)
            .lines
            .iter()
            .map(|l| l.to_string())
            .collect();
        let first = rows.iter().position(|l| l.contains("cargo build")).unwrap();
        let second = rows.iter().position(|l| l.contains("cargo test")).unwrap();
        assert_eq!(second, first + 1, "两张工具卡之间不空行: {rows:?}");
        let user = rows.iter().position(|l| l.contains("接着说")).unwrap();
        assert_eq!(rows[user - 1], "", "工具卡与消息之间要空一行: {rows:?}");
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

    /// /compact 走后台总线，不阻塞主循环；single-flight 阻止重复任务。
    #[tokio::test]
    async fn compact_runs_in_background_and_reports_result() {
        let mut app = test_app().await;

        app.request_compact();
        assert!(
            app.main.chat.entries.iter().any(|e| matches!(
                e,
                ChatEntry::SystemInfo { text } if text.contains("正在压缩")
            )),
            "应入列压缩中提示"
        );
        let command = app
            .drain_backend_commands()
            .pop()
            .expect("应提交 compact 命令");

        app.request_compact();
        assert!(
            app.main.chat.entries.iter().any(|e| matches!(
                e,
                ChatEntry::SystemInfo { text } if text.contains("已在后台")
            )),
            "压缩进行中重复触发应提示"
        );
        assert!(app.drain_backend_commands().is_empty());

        let mut bus = crate::app::async_ops::CommandBus::spawn(app.agent.client.clone());
        bus.send(command).unwrap();
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), bus.result())
            .await
            .expect("compact 后台结果应在 5s 内到达")
            .expect("后台结果");
        app.apply_backend_result(result);

        assert!(
            app.main.chat.entries.iter().any(|e| matches!(
                e,
                ChatEntry::Error { text } if text.starts_with("compact 失败")
            )),
            "压缩失败原因应展示（不再静默假成功）"
        );
    }
}
