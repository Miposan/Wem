//! 对话渲染管线与布局：逐块缓存 → 流式增量 → 虚拟窗口 + 滚动 / 吸附 pin /
//! 跳底按钮。条目怎么画见 entries，工具卡见 tool_cards。

use ratatui::layout::Rect;
use ratatui::{
    Frame,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Clear, Paragraph},
};
use unicode_width::UnicodeWidthStr;

use super::entries::{push_assistant, push_sub_agent, push_user_message, render_welcome};
use super::tool_cards::{line_sink, multiline_prefixed};
use crate::app::chat::{
    BlockKey, Dirty, Region, StreamingRender, VisualBlock, group_is_edit, tool_groups,
};
use crate::app::{App, ChatEntry, ChatState, ChatView, ThinkingKey, ToolCallStatus};
use crate::ui::{layout, streaming, text, theme};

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
    // 前插过历史：把新增行数补进 offset，视图停在原来的内容上，不跳到新顶端
    if let Some(before) = scroll.anchor_before.take() {
        scroll.offset = scroll.offset.saturating_add(total.saturating_sub(before));
    }
    scroll.last_total = total;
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
    chat.group_click_rows.clear();
    for (i, b) in blocks.iter().enumerate() {
        for (rel, entry_idx) in &b.tool_targets {
            let vr = starts[i] + rel;
            if in_window(vr) {
                chat.tool_click_rows.push((term_row(vr), *entry_idx));
            }
        }
        // 组头行单独记一份：组头与批内第一张卡是不同行，点击语义也不同
        for (rel, start, len) in &b.group_targets {
            let vr = starts[i] + rel;
            if in_window(vr) {
                chat.group_click_rows.push((term_row(vr), *start, *len));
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
        let glyph = text::spinner_char(tick);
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
        let truncated = text::truncate_width(first_line, avail);
        // 样式与消息本体同源（entries::push_user_message）：暗底铺满整行。
        // 此前这里只画「❯ + 文字」、用默认底色——顶端那条于是像一段裸文本，
        // 与它代表的用户消息块对不上
        let bg = theme::user_msg_bg();
        let mut line = Line::from(vec![
            Span::styled(
                prefix,
                Style::default()
                    .fg(theme::success())
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(truncated, Style::default().fg(theme::text()).bg(bg)),
        ]);
        text::fill_bg(&mut line, pin_w as usize, bg);
        f.render_widget(
            Paragraph::new(line),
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
pub(super) type LineTarget = (usize, usize);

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

/// 把 entries 切成渲染单元（工具组整组算一个，其余条目各一个），填进复用
/// 缓冲。规则：**前后都是工具卡时不空行，其余情况空一行**——连续的读 / 搜 /
/// 跑本来就是一件事的步骤，中间的空行只是把屏占满
fn fill_regions(entries: &[ChatEntry], out: &mut Vec<Region>) {
    out.clear();
    let groups = tool_groups(entries);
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
}

/// 测试用：一次性切出渲染单元
#[cfg(test)]
fn regions(entries: &[ChatEntry]) -> Vec<Region> {
    let mut out = Vec::new();
    fill_regions(entries, &mut out);
    out
}

/// 块内有没有运行中的工具卡：只有这种块需要逐秒重建（卡上耗时一秒一变）
fn region_animating(chat: &ChatState, region: &Region) -> bool {
    chat.entries[region.start..region.start + region.len]
        .iter()
        .any(|e| {
            matches!(
                e,
                ChatEntry::ToolCard {
                    status: ToolCallStatus::Running,
                    ..
                }
            )
        })
}

/// 就地算出块的重建键：宽度 / 主题 / 块内条目版本 / 本块展开态 / 区间 / 秒级戳。
/// 键相同即复用整块；`open` 把「这块开不开」纳入键——点击展开只让这一块重建。
///
/// 写成「填进 out」而不是「返回新键」，是因为比较也要一次键：每个键自带两个
/// Vec，全量比较时每个块都分配一次，长对话里就是每帧几毫秒的无谓开销
fn fill_block_key(chat: &ChatState, region: &Region, width: usize, now: u64, out: &mut BlockKey) {
    out.width = width;
    out.theme = theme::current_name_static();
    out.revs.clear();
    out.revs.extend(
        (region.start..region.start + region.len)
            .map(|i| chat.entry_rev.get(i).copied().unwrap_or(0)),
    );
    out.open.clear();
    if region.len > 1 {
        out.open.push(chat.group_open(
            region.start,
            group_is_edit(&chat.entries, region.start, region.len),
        ));
        // 批内每张卡的开合也要进键：否则点开子卡时键不变、块被复用
        out.open
            .extend(
                (region.start..region.start + region.len).map(|i| match chat.entries.get(i) {
                    Some(ChatEntry::ToolCard { name, .. }) => chat.tool_open(i, name),
                    _ => false,
                }),
            );
    } else {
        out.open.push(match chat.entries.get(region.start) {
            Some(ChatEntry::ToolCard { name, .. }) => chat.tool_open(region.start, name),
            Some(ChatEntry::AssistantText { .. }) => {
                chat.thinking_open(ThinkingKey::Entry(region.start))
            }
            _ => false,
        });
    }
    out.span = (region.start, region.len);
    // 含运行中工具卡的块才带上秒级戳（耗时文本一秒一变）；其余恒 0，不因此重建
    out.secs = if region_animating(chat, region) {
        now
    } else {
        0
    };
    out.lead_blank = region.lead_blank;
}

/// 一次性键（测试用）：内部仍只有 fill_block_key 一份实现
#[cfg(test)]
fn block_key_at(chat: &ChatState, region: &Region, width: usize, now: u64) -> BlockKey {
    let mut key = BlockKey::default();
    fill_block_key(chat, region, width, now, &mut key);
    key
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
///
/// 三条路径对应三种「变了什么」：
/// - 什么都没变 → 只重建含运行中工具卡的块（耗时文本一秒一变），成本与对话
///   长度无关——按键、滚动、纯打字都走这里；
/// - 某几条就地变了 → 二分定位所属块，只重建那几块；
/// - 结构变了 / 宽度主题变了 → 重切区块，逐块比键（键就地算进复用缓冲）。
fn ensure_blocks(chat: &mut ChatState, tick: u32, width: usize) {
    let theme_name = theme::current_name_static();
    let now = secs_now();
    let dirty = std::mem::replace(&mut chat.dirty, Dirty::Clean);
    let layout_changed = chat.render.width != width || chat.render.theme != theme_name;

    if layout_changed || matches!(dirty, Dirty::All) || chat.render.regions.is_empty() {
        let mut regions = std::mem::take(&mut chat.render.regions);
        fill_regions(&chat.entries, &mut regions);
        if chat.render.blocks.len() != regions.len() {
            chat.render
                .blocks
                .resize_with(regions.len(), VisualBlock::default);
        }
        chat.render.regions = regions;
        chat.render.animating.clear();
        for i in 0..chat.render.regions.len() {
            refresh_block(chat, i, tick, width, now);
        }
    } else if let Dirty::Entries(mut idxs) = dirty {
        idxs.sort_unstable();
        idxs.dedup();
        for idx in idxs {
            if let Some(i) = block_of(&chat.render.regions, idx) {
                refresh_block(chat, i, tick, width, now);
            }
        }
    }

    // 运行中工具卡的耗时文本一秒一变：逐秒重建名单里的块（不扫全量块）
    for k in 0..chat.render.animating.len() {
        let i = chat.render.animating[k];
        refresh_block(chat, i, tick, width, now);
    }
    chat.render.width = width;
    chat.render.theme = theme_name;
}

/// 第 idx 条属于哪一块（regions 按 start 升序且首尾相接，二分即得）
fn block_of(regions: &[Region], idx: usize) -> Option<usize> {
    let i = regions.partition_point(|r| r.start <= idx).checked_sub(1)?;
    let region = regions.get(i)?;
    (idx < region.start + region.len).then_some(i)
}

/// 重建第 i 块（仅当它的键变了），并把它的「逐秒重建」身份同步进 animating 名单。
/// 键就地算进复用缓冲：键没变的块一次分配都不做
fn refresh_block(chat: &mut ChatState, i: usize, tick: u32, width: usize, now: u64) {
    let Some(region) = chat.render.regions.get(i).cloned() else {
        return;
    };
    let mut scratch = std::mem::take(&mut chat.render.key_scratch);
    fill_block_key(chat, &region, width, now, &mut scratch);
    if chat.render.blocks[i].key != scratch {
        let mut fresh = build_block(chat, tick, width, &region);
        fresh.key = std::mem::take(&mut scratch);
        chat.render.blocks[i] = fresh;
    }
    chat.render.key_scratch = scratch;

    let animating = chat.render.blocks[i].animating;
    let listed = chat.render.animating.contains(&i);
    match (animating, listed) {
        (true, false) => chat.render.animating.push(i),
        (false, true) => chat.render.animating.retain(|&k| k != i),
        _ => {}
    }
}

/// 构建一个块的视觉行 + 点击目标（目标已解析成「块内相对视觉行」）。
/// 一个块 = 单个条目，或一个同类工具组。markdown 在已知宽度下预渲染，
/// layout::wrap 仅做安全网再折行。
/// 一个块的**逻辑行**（未 wrap）与其点击目标：(逻辑行号, entry 索引)。
#[derive(Default)]
pub(super) struct LogicalLines {
    pub(super) lines: Vec<Line<'static>>,
    pub(super) thinking_targets: Vec<LineTarget>,
    pub(super) tool_targets: Vec<LineTarget>,
    /// 批组头行：(逻辑行, start, len)——组头与批内第一张卡是**不同行**，
    /// 只凭 entry 索引分不清「点的是组头还是第一张卡」
    pub(super) group_targets: Vec<(usize, usize, usize)>,
    pub(super) user_targets: Vec<LineTarget>,
    pub(super) spinner_rows: Vec<usize>,
}

/// 构建一个块：单条目或一个同类工具组。目标登记的是**逻辑行号**。
fn block_logical(chat: &ChatState, tick: u32, width: usize, region: &Region) -> LogicalLines {
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut thinking_targets: Vec<LineTarget> = Vec::new();
    let mut tool_targets: Vec<LineTarget> = Vec::new();
    let mut group_targets: Vec<(usize, usize, usize)> = Vec::new();
    let mut user_targets: Vec<LineTarget> = Vec::new();
    let mut spinner_rows: Vec<usize> = Vec::new();

    // 块间空行（归属本块首行，见 Region::lead_blank）
    if region.lead_blank {
        lines.push(Line::raw(""));
    }

    if region.len > 1 {
        // 工具批：组头一行 + 展开时的逐卡明细。分组展开判据与点击翻转同源
        let open = chat.group_open(
            region.start,
            group_is_edit(&chat.entries, region.start, region.len),
        );
        // 组头行单独登记：它不属于任何一张卡，点击语义是「开合整批」
        group_targets.push((lines.len(), region.start, region.len));
        line_sink(&mut lines, &mut tool_targets, &mut spinner_rows).group_header(
            chat,
            region.start,
            region.len,
            open,
        );
        for i in region.start..region.start + region.len {
            // 折叠态只留还在跑的那张：进度看不见就等于看不见运行；已落定的
            // 收进组头计数，一屏安静优先。展开态逐张给明细（开合判据同上）
            let running = matches!(
                &chat.entries[i],
                ChatEntry::ToolCard {
                    status: ToolCallStatus::Running,
                    ..
                }
            );
            if open || running {
                line_sink(&mut lines, &mut tool_targets, &mut spinner_rows).tool_card(
                    chat,
                    tick,
                    width,
                    i,
                    &chat.entries[i],
                );
            }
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
            ChatEntry::SubAgentCard { .. } => push_sub_agent(&mut lines, &chat.entries[idx], width),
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
        group_targets,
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
        animating: region_animating(chat, region),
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
        group_targets: lb
            .group_targets
            .into_iter()
            .map(|(li, start, len)| (map(li), start, len))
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
pub(super) fn build_entries_lines(chat: &ChatState, tick: u32, width: usize) -> LogicalLines {
    let mut out = LogicalLines::default();
    for region in regions(&chat.entries) {
        let base = out.lines.len();
        let b = block_logical(chat, tick, width, &region);
        out.lines.extend(b.lines);
        out.thinking_targets
            .extend(b.thinking_targets.into_iter().map(|(li, e)| (base + li, e)));
        out.tool_targets
            .extend(b.tool_targets.into_iter().map(|(li, e)| (base + li, e)));
        out.group_targets.extend(
            b.group_targets
                .into_iter()
                .map(|(li, s, l)| (base + li, s, l)),
        );
        out.user_targets
            .extend(b.user_targets.into_iter().map(|(li, e)| (base + li, e)));
        out.spinner_rows
            .extend(b.spinner_rows.into_iter().map(|r| base + r));
    }
    out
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::test_app;
    use crate::ui::markdown;

    /// 全链路宽度不变量：任意终端宽度下，整份对话（用户消息 / 助手正文 / 标题 /
    /// 表格 / 代码框 / 列表 / 引用 / 工具卡 / 系统提示 / 错误 / 流式正文与流式
    /// 代码围栏）折出来的每一视觉行都不得超过聊天区。
    ///
    /// 实拍症状的两个来源都在这里兜住：某条路径拿着比实际可用宽更大的宽度排版
    /// （流式代码框曾按聊天区宽算内宽，框线右边被顶出 2 列），以及排版宽自带
    /// 20 列地板（聊天区窄于 22 列时正面宽就超了，整行被兜底折行从中间劈开）
    #[tokio::test]
    async fn chat_lines_never_exceed_area_width() {
        let mut app = test_app().await;
        let chat = &mut app.main.chat;
        chat.push_entry(ChatEntry::UserMessage {
            text: "一整段没有空格的中文长文本用来逼硬折行，另外混排 about eighty columns 的英文 \
                   and a very long unbreakable token aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                .into(),
        });
        chat.push_entry(ChatEntry::AssistantText {
            text: "# 一个很长的标题用来试探标题行折得合不合理\n\n\
第一段正文，中文混排 about 80 columns wide 的终端下不应该有任何溢出。折行函数本身也没有「满宽误折」。要精确定位「莫名其妙的换行」，需要你指一下位置：\n\n\
| 字段 | 类型 | 说明 |\n|------|------|------|\n| session_id | String | 会话主键，UUID v7 格式，这里有很长很长的说明文字需要折行 |\n| turn | u32 | 轮次序号 |\n\n\
```rust\nfn main() {\n    println!(\"hello, this line is intentionally long to probe the width and beyond\");\n}\n```\n\n\
- 列表项一：一句话稍微长一点，用来检验列表缩进与折行，以及续行的悬挂缩进是否正确\n- 列表项二：short\n\n\
> 引用块：一段没有空格的引用文本用来检验引用续行的缩进处理是否正确\n\n\
结尾一段。"
                .into(),
            thinking: Some("思考：这里是一些推理过程，长度也挺长的，用来看看折叠与展开的行宽".into()),
            parsed: std::cell::OnceCell::new(),
        });
        chat.push_entry(ChatEntry::ToolCard {
            id: "t1".into(),
            name: "shell_exec".into(),
            args_summary: "cargo test --all-targets -- --nocapture --test-threads=1".into(),
            status: ToolCallStatus::Done,
            result: Some(
                "running 328 tests\n\
test result: ok. 328 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n\
一条很长的中文日志行，用来检验工具卡结果区的折行与悬挂缩进是否守住了宽度上界\n"
                    .into(),
            ),
            summary: Some("跑一遍测试并给出结论".into()),
            progress: None,
            started: std::time::Instant::now(),
            duration: None,
        });
        chat.push_entry(ChatEntry::SystemInfo {
            text: "系统提示：这是一条比较长的系统提示信息，用来检验前缀与折行的配合".into(),
        });
        chat.push_entry(ChatEntry::Error {
            text: "错误：比较长的错误信息，中文混排 error message with some english words".into(),
        });
        chat.push_entry(ChatEntry::SubAgentCard {
            id: "s1".into(),
            title: "子 agent：读一遍仓库".into(),
            done: false,
            failed: false,
            tool_count: 3,
            last_action: "读取 crates/wem-tui/src/ui/chat/view.rs".into(),
            started: std::time::Instant::now(),
        });
        chat.tool_expanded.insert(2);
        chat.streaming_thinking = "流式思考：一段推理".into();
        chat.streaming_text = "流式正文：这一段是没有空格的中文流式输出用来检验增量渲染路径下的行宽上界\n\n\
```rust\nfn main() {\n    println!(\"a streaming fence line that is fairly long to probe the frame\");\n"
            .into();

        for chat_width in [20usize, 24, 30, 40, 60, 80, 100] {
            // 宽度变了缓存必须作废（StreamingRender 自己按 width 重置）
            for (i, line) in full_visual_of(&mut app.main.chat, 0, chat_width)
                .iter()
                .enumerate()
            {
                assert!(
                    line.width() <= chat_width,
                    "聊天区 {chat_width} 列：第 {i} 行 {} 列越界: {:?}",
                    line.width(),
                    line.to_string()
                );
            }
        }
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
        let md_w = streaming::body_width(width);
        let mut md = markdown::render_parsed(&markdown::parse(&app.main.chat.streaming_text), md_w);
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

    /// 相邻的工具卡成一批（命令也一样）：两条命令折叠成一行组头，展开后逐条
    /// 可见——一屏安静优先，组头给出「几次 / 出没出事 / 多久」
    #[tokio::test]
    async fn shell_calls_fold_into_one_batch_header() {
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
                duration: None,
            });
        }
        let rows: Vec<String> = build_entries_lines(&app.main.chat, 0, 80)
            .lines
            .iter()
            .map(|l| l.to_string())
            .collect();
        assert_eq!(rows.len(), 1, "折叠态只有一行组头: {rows:?}");
        assert!(rows[0].contains("🛠 2 次工具"), "{rows:?}");

        // 展开（Ctrl+O 开合最新一批）：命令逐条回到屏上
        app.main.chat.toggle_latest_group();
        let joined = build_entries_lines(&app.main.chat, 0, 80)
            .lines
            .iter()
            .map(|l| l.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("cargo test --all"), "{joined}");
        assert!(joined.contains("cargo build"), "{joined}");
    }

    #[tokio::test]
    async fn render_fills_tool_click_rows() {
        let mut app = test_app().await;
        app.main.chat.push_entry(ChatEntry::ToolCard {
            id: "t1".into(),
            name: "read_file".into(),
            args_summary: "a.md".into(),
            status: ToolCallStatus::Done,
            result: Some("  1\thello\n".into()),
            summary: None,
            progress: None,
            started: std::time::Instant::now(),
            duration: None,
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
            duration: None,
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
            duration: None,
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
                duration: None,
            });
        }
        app.main.chat.push_entry(ChatEntry::UserMessage {
            text: "接着说".into(),
        });
        // 逐卡可见才谈得上「卡与卡之间」的空行：摊开这一批
        app.main.chat.toggle_latest_group();
        let rows: Vec<String> = build_entries_lines(&app.main.chat, app.tick_frame, 80)
            .lines
            .iter()
            .map(|l| l.to_string())
            .collect();
        let first = rows.iter().position(|l| l.contains("cargo build")).unwrap();
        let second = rows.iter().position(|l| l.contains("cargo test")).unwrap();
        assert!(
            rows[first..=second].iter().all(|l| !l.is_empty()),
            "两张工具卡之间不空行: {rows:?}"
        );
        let user = rows.iter().position(|l| l.contains("接着说")).unwrap();
        assert_eq!(rows[user - 1], "", "工具卡与消息之间要空一行: {rows:?}");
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

    /// 批内单卡的开合必须进块重建键：否则点开子卡时键没变、块被复用，
    /// 画面一动不动（「点击展开子折叠没反应」的真因——旧用例走的是
    /// 不带缓存的逻辑行路径，所以一直绿）
    #[test]
    fn block_key_tracks_card_open_inside_a_batch() {
        let mut chat = ChatState::new();
        for (i, arg) in ["a.md", "b.md"].iter().enumerate() {
            chat.push_entry(ChatEntry::ToolCard {
                id: format!("t{i}"),
                name: "read_file".into(),
                args_summary: (*arg).into(),
                status: ToolCallStatus::Done,
                result: Some("ok".into()),
                summary: None,
                progress: None,
                started: std::time::Instant::now(),
                duration: None,
            });
        }
        let region = Region {
            start: 0,
            len: 2,
            lead_blank: false,
        };
        let before = block_key_at(&chat, &region, 80, 0);
        chat.toggle_tool(1, "read_file");
        let after = block_key_at(&chat, &region, 80, 0);
        assert_ne!(before, after, "子卡开合要改变块键，否则画面不重建");
    }

    /// 纯打字不该让块缓存失效——失效只由内容/展开态推进。否则每个键都要为
    /// 全部条目重算块键，输入延迟会与整段对话长度成正比（中文输入法每帧
    /// 都要回显，感知尤其明显）
    #[tokio::test]
    async fn typing_does_not_invalidate_the_block_cache() {
        use crossterm::event::KeyCode;
        let mut app = test_app().await;
        let before = app.main.chat.dirty.is_clean();
        app.handle_key(crate::test_support::key(KeyCode::Char('中')));
        assert_eq!(
            app.main.chat.dirty.is_clean(),
            before,
            "打字不该让块缓存失效"
        );

        // 内容变了才失效（这条同时守住「新加写入路径必须经 touch」）
        app.main.chat.push_entry(ChatEntry::UserMessage {
            text: "内容变了".into(),
        });
        assert!(!app.main.chat.dirty.is_clean(), "内容变化要让块缓存失效");
    }
}
