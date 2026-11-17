//! 工具展示：单张工具卡 + 探索组，折叠摘要与结果区（diff 着色、行数上限）。

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::view::LineTarget;
use crate::app::tool_display::{is_edit_tool, is_known, is_shell_tool};
use crate::app::{ChatEntry, ChatState, ToolCallStatus};
use crate::ui::{text, theme};

// ─── 工具卡渲染（单卡 + 探索组）────────────────────────────────

/// 多行文本逐行加前缀（系统提示 / 错误）。整段塞进一个 span 的话，超宽由
/// wrap 断行，续行不带前缀、落到第 1 列——破了「所有消息类型的内容从同一列
/// 开始」的全局约定（/permissions 这类多行输出整段错列）
pub(super) fn multiline_prefixed(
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
        text::fill_bg(&mut line, width, bg);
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
    let chunks = text::split_width(cmd, chunk_w, 2000);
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
pub(super) fn explore_items(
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
pub(super) struct LineSink<'a> {
    lines: &'a mut Vec<Line<'static>>,
    tool_targets: &'a mut Vec<LineTarget>,
    spinner_rows: &'a mut Vec<usize>,
}

/// 工具卡分支的落点（三处都要写，打包传；借用在单次调用内结束）
pub(super) fn line_sink<'a>(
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
    pub(super) fn group_header(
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
            (text::spinner_char(tick).to_string(), theme::accent())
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
                format!(" {}", text::fmt_elapsed(earliest.elapsed())),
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
    pub(super) fn tool_card(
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
                text::spinner_char(tick).to_string(),
                theme::accent(),
                theme::text(),
            ),
            ToolCallStatus::Done => ("●".to_string(), theme::success(), theme::text()),
            ToolCallStatus::Error => ("●".to_string(), theme::error(), theme::error()),
        };
        // 执行中显示已耗时（长命令一眼看出卡没卡；随 tick 每帧刷新）
        let elapsed_span = if matches!(status, ToolCallStatus::Running) {
            Span::styled(
                format!(" {}", text::fmt_elapsed(started.elapsed())),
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
        let clean = result.as_ref().map(|r| text::strip_ansi(r));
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
                format!(" ({})", text::truncate_path(args_summary, args_budget)),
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
            // 进度按剩余宽截断（「  · 」占 4 列）：写死一个额度的话，窄终端上
            // 这行会越过聊天区，被兜底折行劈成两行
            lines.push(Line::from(vec![
                Span::styled("  · ", Style::default().fg(theme::subtle())),
                Span::styled(
                    text::truncate_width(p, width.saturating_sub(4)),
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
                    let chunks = text::split_width(text, chunk_w, cap);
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
                    let chunks = text::split_width(text, chunk_w, tail_budget);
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
                    let chunks = text::split_width(text, chunk_w, 2000);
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

    use super::super::view::{LogicalLines, build_entries_lines};
    use crate::test_support::test_app;
    use crate::ui::layout;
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
            tool_summary(
                "shell_exec",
                "running 328 tests\n...\n\ntest result: ok. 328 passed\n"
            ),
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
}
