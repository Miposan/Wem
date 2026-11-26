//! 工具展示：单张工具卡 + 工具批组头，折叠摘要与结果区（diff 着色、行数上限）。
//!
//! 两条减噪规则贯穿本文件：**默认态（完成）不抢注意力，异常才跳出来**——
//! 成功的工具调用是背景（灰点、不报耗时、折进组头计数），失败 / 运行中才
//! 用亮色和红字占屏。

use std::time::{Duration, Instant};

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::view::LineTarget;
use crate::app::tool_display::{is_edit_tool, is_known, is_shell_tool};
use crate::app::{ChatEntry, ChatState, ToolCallStatus};
use crate::ui::base::text;
use crate::ui::base::theme;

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
/// 「… +N 行」提示；编辑类（apply_patch 的 diff）不设上限——改了什么全在
/// diff 里，截断等于看不到
const EXPANDED_MAX_ROWS: usize = 20;

/// 一次工具调用超过这个时长才值得在卡上报耗时。正常速度是背景，
/// 「0.3s 读了个文件」不是信息——写出来只是给屏幕添小字
const SLOW_CALL: Duration = Duration::from_secs(5);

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
/// 用正文色（比摘要亮一档），与结果区一眼分开。完成态的卡由调用方压暗一档
/// （inactive）——落定后它只是记录，不再是「正在跑」的现场
fn push_command_line(lines: &mut Vec<Line<'static>>, cmd: &str, width: usize, style: Style) {
    let chunk_w = width.saturating_sub(4).max(1);
    let chunks = text::split_width(cmd, chunk_w, 2000);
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

// ─── 工具批的聚合态（组头一行要说的三件事）────────────────────

/// 一批相邻工具卡的聚合：**几次 / 出没出事 / 多久**。组头只说这三件事，
/// 逐卡明细留给展开态——一屏十几次调用是常态，全摊开等于没有对话
struct BatchStat {
    /// 批里还有卡在跑（组头据此显示「运行中」而不是「全部完成」）
    running: bool,
    errors: u32,
    /// 已落定耗时的合计（运行中的卡还没有时长，不参与）
    total: Duration,
    /// 批内最早一张的开始时刻——运行中组的计时起点
    earliest: Option<Instant>,
}

fn batch_stat(chat: &ChatState, start: usize, len: usize) -> BatchStat {
    let mut st = BatchStat {
        running: false,
        errors: 0,
        total: Duration::ZERO,
        earliest: None,
    };
    for e in &chat.entries[start..start + len] {
        let ChatEntry::ToolCard {
            status,
            started,
            duration,
            ..
        } = e
        else {
            continue;
        };
        match status {
            ToolCallStatus::Running => {
                st.running = true;
                st.earliest = Some(st.earliest.map_or(*started, |t: Instant| t.min(*started)));
            }
            ToolCallStatus::Error => {
                st.errors += 1;
                st.total += duration.unwrap_or_default();
            }
            ToolCallStatus::Done => st.total += duration.unwrap_or_default(),
        }
    }
    st
}

impl LineSink<'_> {
    /// 一批工具卡的组头：`▸ 🛠 7 次工具 · 全部完成 · 12s`。
    /// 点击组行 toggle 整批（target 在调用处登记）
    ///
    /// 该安静的地方就要安静：一次回复里十几次工具调用逐张成卡，屏幕全是
    /// 结构相同的行。组头只说三件事——几次、出没出事、多久；明细在展开态。
    /// 失败计数是唯一必须用红的地方（用户看到红字就知道该展开），运行中
    /// 报「运行中」+ 已跑时长；**全部完成不报绿点也不逐张报耗时**——成功
    /// 是常态，异常才该跳出来
    pub(super) fn group_header(&mut self, chat: &ChatState, start: usize, len: usize, open: bool) {
        let st = batch_stat(chat, start, len);
        let arrow = if open { "▾ " } else { "▸ " };
        let mut spans = vec![Span::styled(arrow, Style::default().fg(theme::accent()))];
        // 图标 + 次数：落定后压到 inactive 一档（默认态不该抢注意力）
        let head = if st.running {
            theme::text()
        } else {
            theme::inactive()
        };
        spans.push(Span::styled(
            format!("🛠 {len} 次工具"),
            Style::default().fg(head),
        ));
        if st.running {
            spans.push(Span::styled(
                " · 运行中",
                Style::default()
                    .fg(theme::accent())
                    .add_modifier(Modifier::BOLD),
            ));
        } else if st.errors > 0 {
            // 含失败的批**默认仍折叠**（一屏安静优先），但红字计数给出入口线索
            spans.push(Span::styled(
                format!(" · {} 失败", st.errors),
                Style::default()
                    .fg(theme::error())
                    .add_modifier(Modifier::BOLD),
            ));
        } else {
            spans.push(Span::styled(
                " · 全部完成",
                Style::default().fg(theme::inactive()),
            ));
        }
        // 耗时：运行中＝整批已跑多久（从最早一张算）；落定后＝合计，
        // 只在慢批（超过单卡阈值）或有失败时补——「0.4s 干了 5 件事」不是信息
        let elapsed = if st.running {
            st.earliest.map(|t| t.elapsed())
        } else if st.errors > 0 || st.total > SLOW_CALL {
            Some(st.total)
        } else {
            None
        };
        // 不足 1 秒不报：刚起跑那一帧是「· 0s」，纯噪声
        if let Some(d) = elapsed.filter(|d| *d >= Duration::from_secs(1)) {
            spans.push(Span::styled(
                format!(" · {}", text::fmt_elapsed(d)),
                Style::default().fg(theme::subtle()),
            ));
        }
        // 组头本身不带 spinner 字形（运行中由组内那张卡的 spinner 交代）：
        // 不登记 spinner_rows，免得帧内补丁找不到落点
        self.lines.push(Line::from(spans));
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
            duration,
            ..
        } = card
        else {
            return;
        };
        // 状态点（2 列，对齐助手 ● gutter）。**完成态降级**：成功是常态，
        // 每张卡都用绿点 + 耗时喊一遍，屏幕就成了噪声墙；失败才是要跳出来
        // 的异常——红点 + 工具名一起标红。运行中一律 accent——与单元条
        // status_glyph、观察视图标题同一个色号，「运行中」全屏一个说法
        let (dot, dot_color, name_color) = match status {
            ToolCallStatus::Running => (
                text::spinner_char(tick).to_string(),
                theme::accent(),
                theme::text(),
            ),
            ToolCallStatus::Done => ("●".to_string(), theme::inactive(), theme::inactive()),
            ToolCallStatus::Error => ("●".to_string(), theme::error(), theme::error()),
        };
        // 耗时只在异常处补：运行中每帧刷新（长命令一眼看出卡没卡）、失败报
        // 「多久之后炸的」、完成态只报慢调用（>5s）。完成态默认不报耗时——
        // 正常速度是背景，不是信息
        let elapsed = match status {
            ToolCallStatus::Running => Some(started.elapsed()),
            ToolCallStatus::Done => duration.filter(|d| *d > SLOW_CALL),
            // 失败：耗时也是线索，但 0s 不是线索
            ToolCallStatus::Error => duration.filter(|d| d.as_secs() >= 1),
        };
        let elapsed_text = elapsed
            .map(|d| format!(" {}", text::fmt_elapsed(d)))
            .unwrap_or_default();
        let elapsed_w = UnicodeWidthStr::width(elapsed_text.as_str());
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
                + elapsed_w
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
                .saturating_sub(2 + 2 + UnicodeWidthStr::width(verb) + elapsed_w + 3)
                .max(8);
            title_spans.push(Span::styled(
                format!(" ({})", text::truncate_path(args_summary, args_budget)),
                Style::default().fg(theme::subtle()),
            ));
        }
        if !elapsed_text.is_empty() {
            title_spans.push(Span::styled(
                elapsed_text,
                Style::default().fg(theme::subtle()),
            ));
        }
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
            // 命令也是「跑了什么」的正文：完成态压暗，运行中保持亮
            let cmd_style = Style::default().fg(if matches!(status, ToolCallStatus::Done) {
                theme::inactive()
            } else {
                theme::text()
            });
            push_command_line(lines, cmd, width, cmd_style);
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
                // 铺 EXPANDED_MAX_ROWS 行，编辑类不设限。截的是头尾各半：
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
                // 头部预算 + 尾部预算（编辑类不设限：diff 全文就是它的信息）
                let unlimited = is_edit_tool(name);
                let (head_top, tail_top) = if unlimited {
                    (usize::MAX, 0usize)
                } else {
                    (EXPANDED_MAX_ROWS / 2, EXPANDED_MAX_ROWS / 2)
                };
                let mut head_budget = head_top;
                let mut head_shown = 0usize;
                for (text, style) in &prepared {
                    // 多切一段用来判断「这一行放不放得下」
                    let cap = if unlimited {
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
                            format!("… +{hidden} 行（Ctrl+O 展开）"),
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

/// 工具折叠摘要：按工具语义化（避免拿内容首行当摘要——read_file 首行是带行号的内容，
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
        "read_file" => format!("读取 {} 行", res.lines().count()),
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
    use crate::ui::base::layout;
    use ratatui::layout::Rect;

    #[test]
    fn tool_summary_semantics() {
        // read_file → 行数；编辑类（apply_patch）→ diff 统计；其他 → 首行截短
        assert_eq!(
            tool_summary("read_file", "  1\thello\n  2\tworld\n"),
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
        assert_eq!(strip_patch_banner("read_file", ok), ok, "非补丁工具不裁");
    }

    /// 展开态：单卡最多铺 EXPANDED_MAX_ROWS 行，其余收进「还有 N 行」——
    /// 几百行的读取结果不该把整屏对话顶走；编辑类（diff）不设上限。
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
            name: "read_file".into(),
            args_summary: "big.txt".into(),
            status: ToolCallStatus::Done,
            result: Some(body),
            summary: Some("读取 100 行".into()),
            progress: None,
            started: std::time::Instant::now(),
            duration: None,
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
    }

    /// 编辑类（diff）展开不设行数上限：diff 全文就是它的信息，截断等于看不到
    #[tokio::test]
    async fn edit_card_expands_without_row_cap() {
        let mut app = test_app().await;
        let body: String = (1..=60).map(|i| format!("+第 {i} 行\n")).collect();
        app.main.chat.push_entry(ChatEntry::ToolCard {
            id: "t1".into(),
            name: "apply_patch".into(),
            args_summary: "a.rs".into(),
            status: ToolCallStatus::Done,
            result: Some(body),
            summary: Some("+60".into()),
            progress: None,
            started: std::time::Instant::now(),
            duration: None,
        });
        let rows: Vec<String> = build_entries_lines(&app.main.chat, 0, 80)
            .lines
            .iter()
            .map(|l| l.to_string())
            .collect();
        let shown = rows.iter().filter(|l| l.contains("第 ")).count();
        assert!(shown >= 60, "diff 全文可见，实际 {shown} 行: {rows:?}");
    }

    /// 结果行的折行续行要悬挂缩进（四空格），不是掉到第 1 列另起一块
    #[tokio::test]
    async fn long_result_line_indents_continuation() {
        let mut app = test_app().await;
        let long = "x".repeat(300);
        app.main.chat.push_entry(ChatEntry::ToolCard {
            id: "t1".into(),
            name: "read_file".into(),
            args_summary: "wide.txt".into(),
            status: ToolCallStatus::Done,
            result: Some(long),
            summary: None,
            progress: None,
            started: std::time::Instant::now(),
            duration: None,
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
            duration: None,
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
            duration: None,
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
            duration: None,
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
            .apply_event(&wem_protocol::agent::event::AgentEvent::ToolCallBegin {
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
            duration: None,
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
            duration: None,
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
            name: "read_file".into(),
            args_summary: "a.md".into(),
            status: ToolCallStatus::Done,
            result: Some("  1\thello\n  2\tworld\n".into()),
            summary: None,
            progress: None,
            started: std::time::Instant::now(),
            duration: None,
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

    // ─── 减噪：完成态降级（N1）+ 工具批组头（N2）─────────────────

    /// 渲染整份 entries 的文本行（宽 80）
    fn rows(chat: &ChatState) -> Vec<String> {
        build_entries_lines(chat, 0, 80)
            .lines
            .iter()
            .map(|l| l.to_string())
            .collect()
    }

    /// 测试用工具卡：只关心状态与终态耗时
    fn card(
        name: &str,
        arg: &str,
        status: ToolCallStatus,
        duration: Option<Duration>,
    ) -> ChatEntry {
        ChatEntry::ToolCard {
            id: String::new(),
            name: name.into(),
            args_summary: arg.into(),
            status,
            result: Some("  1\thello\n".into()),
            summary: None,
            progress: None,
            started: std::time::Instant::now(),
            duration,
        }
    }

    /// 完成态不报耗时：只有慢调用（>5s）才在标题尾补「· 12s」。每张卡都自带
    /// 耗时的日子，一屏工具调用全是小字噪声——默认态不该抢注意力
    #[tokio::test]
    async fn done_card_reports_elapsed_only_when_slow() {
        let mut fast = test_app().await;
        fast.main.chat.push_entry(card(
            "read_file",
            "a.md",
            ToolCallStatus::Done,
            Some(Duration::from_millis(300)),
        ));
        let row = rows(&fast.main.chat).remove(0);
        assert!(row.contains("Read"), "标题仍是动词打头: {row}");
        assert!(!row.contains("0s"), "快速完成不报耗时: {row}");

        let mut slow = test_app().await;
        slow.main.chat.push_entry(card(
            "read_file",
            "a.md",
            ToolCallStatus::Done,
            Some(Duration::from_secs(12)),
        ));
        let row = rows(&slow.main.chat).remove(0);
        assert!(row.contains("12s"), "慢调用要报耗时: {row}");
    }

    /// 失败态：红色 Failed 动词 + 耗时（多久之后炸的）——异常才允许喊
    #[tokio::test]
    async fn error_card_reports_elapsed_and_failure_in_error_color() {
        let mut app = test_app().await;
        app.main.chat.push_entry(card(
            "shell_exec",
            "cargo test",
            ToolCallStatus::Error,
            Some(Duration::from_secs(3)),
        ));
        let lines = build_entries_lines(&app.main.chat, 0, 80).lines;
        let title = lines[0].to_string();
        assert!(title.contains("Failed"), "失败动词: {title}");
        assert!(title.contains("3s"), "失败要报耗时: {title}");
        let verb = lines[0]
            .spans
            .iter()
            .find(|s| s.content.contains("Failed"))
            .expect("标题行要有失败动词");
        assert_eq!(verb.style.fg, Some(theme::error()), "失败动词用 error 色");
    }

    /// 相邻的工具卡折成一行组头：`▸ 🛠 3 次工具 · 全部完成`。折叠态只占一行，
    /// 快批不报耗时——组头是为了安静，不是为了换一行字继续吵
    #[tokio::test]
    async fn batch_header_counts_tools_and_stays_quiet() {
        let mut app = test_app().await;
        for arg in ["a.md", "b.md", "c.md"] {
            app.main.chat.push_entry(card(
                "read_file",
                arg,
                ToolCallStatus::Done,
                Some(Duration::from_millis(100)),
            ));
        }
        let rows = rows(&app.main.chat);
        assert_eq!(rows.len(), 1, "折叠态只有一行组头: {rows:?}");
        assert!(rows[0].contains("🛠 3 次工具"), "{rows:?}");
        assert!(rows[0].contains("全部完成"), "{rows:?}");
        assert!(!rows[0].contains("0s"), "快批不报耗时: {rows:?}");
        assert!(!rows[0].contains('●'), "完成态不摆绿点: {rows:?}");
    }

    /// 慢批才报合计耗时：这批工具总共跑了多久，是「为什么这么慢」的线索
    #[tokio::test]
    async fn slow_batch_reports_total_elapsed() {
        let mut app = test_app().await;
        for arg in ["cargo build", "cargo test"] {
            app.main.chat.push_entry(card(
                "shell_exec",
                arg,
                ToolCallStatus::Done,
                Some(Duration::from_secs(4)),
            ));
        }
        let rows = rows(&app.main.chat);
        assert!(rows[0].contains("8s"), "两笔 4s 合计 8s: {rows:?}");
    }

    /// 失败计数是组头唯一用红的地方：含失败的批**默认仍折叠**（一屏安静优先），
    /// 红字计数给出「该展开看看」的入口线索
    #[tokio::test]
    async fn batch_header_flags_failures_in_error_color() {
        let mut app = test_app().await;
        app.main.chat.push_entry(card(
            "read_file",
            "a.md",
            ToolCallStatus::Done,
            Some(Duration::from_millis(100)),
        ));
        app.main.chat.push_entry(card(
            "grep",
            "todo",
            ToolCallStatus::Error,
            Some(Duration::from_secs(2)),
        ));
        app.main.chat.push_entry(card(
            "grep",
            "fixme",
            ToolCallStatus::Done,
            Some(Duration::from_millis(100)),
        ));
        let lines = build_entries_lines(&app.main.chat, 0, 80).lines;
        let head = lines[0].to_string();
        assert!(head.contains("🛠 3 次工具"), "{head}");
        assert!(head.contains("1 失败"), "{head}");
        assert!(!head.contains("全部完成"), "有失败就不报全部完成: {head}");
        let mark = lines[0]
            .spans
            .iter()
            .find(|s| s.content.contains("失败"))
            .expect("失败计数要在组头");
        assert_eq!(mark.style.fg, Some(theme::error()), "失败计数用 error 色");
        assert_eq!(lines.len(), 1, "含失败的批默认仍折叠");
    }

    /// 运行中的批：组头报「运行中」+ 已跑时长，组内正在跑的那张保持可见
    /// （否则看不见进度）；已落定的收进组头计数
    #[tokio::test]
    async fn running_batch_keeps_the_running_card_visible() {
        let mut app = test_app().await;
        app.main.chat.push_entry(card(
            "read_file",
            "a.md",
            ToolCallStatus::Done,
            Some(Duration::from_millis(100)),
        ));
        app.main.chat.push_entry(card(
            "shell_exec",
            "cargo test",
            ToolCallStatus::Running,
            None,
        ));
        let rows = rows(&app.main.chat);
        assert!(rows[0].contains("🛠 2 次工具"), "{rows:?}");
        assert!(rows[0].contains("运行中"), "{rows:?}");
        assert!(
            rows.iter().any(|r| r.contains("cargo test")),
            "运行中的那张要可见: {rows:?}"
        );
        assert!(
            !rows.iter().any(|r| r.contains("a.md")),
            "已完成的那张收进组头: {rows:?}"
        );
    }

    /// 组头两条入口都能开合：鼠标单击组头行、键盘 Ctrl+O（最新一批）。
    /// 两者都走 chat.rs 的 group_open / toggle_group 同一份判据
    #[tokio::test]
    async fn batch_group_opens_by_click_and_by_keyboard() {
        let mut app = test_app().await;
        for arg in ["a.md", "b.md", "c.md"] {
            app.main.chat.push_entry(card(
                "read_file",
                arg,
                ToolCallStatus::Done,
                Some(Duration::from_millis(100)),
            ));
        }
        let LogicalLines {
            lines,
            tool_targets,
            group_targets,
            ..
        } = build_entries_lines(&app.main.chat, app.tick_frame, 80);
        assert!(tool_targets.is_empty(), "折叠时没有卡行可点");
        assert_eq!(group_targets.len(), 1, "折叠时只有组头可点");
        assert_eq!(group_targets[0].1, 0, "组头的目标是组首条目");
        // 模拟 render_in_area 的 tool_click_rows 填充
        let (_visual, offsets) = layout::wrap_lines_with_offsets(&lines, 80);
        app.main.chat.tool_click_rows = tool_targets
            .iter()
            .filter_map(|(li, ei)| offsets.get(*li).map(|r| (*r as u16, *ei)))
            .collect();
        app.main.chat.group_click_rows = group_targets
            .iter()
            .filter_map(|(li, start, len)| offsets.get(*li).map(|r| (*r as u16, *start, *len)))
            .collect();

        assert!(!app.main.chat.group_open(0, false), "默认折叠");
        let (row, _, _) = app.main.chat.group_click_rows[0];
        app.handle_tool_click(row);
        assert!(app.main.chat.group_open(0, false), "单击组头展开");
        let expanded = rows(&app.main.chat);
        assert!(
            expanded.iter().any(|r| r.contains("a.md")),
            "展开后逐卡可见: {expanded:?}"
        );
        app.handle_tool_click(row);
        assert!(!app.main.chat.group_open(0, false), "再点收起");

        // 键盘通路：Ctrl+O 逐级展开最新一批——摊开清单 → 全部明细 → 收起
        app.main.chat.toggle_latest_group();
        assert!(app.main.chat.group_open(0, false), "第一档：摊开清单");
        app.main.chat.toggle_latest_group();
        assert!(app.main.chat.group_open(0, false), "第二档：清单保持展开");
        assert!(
            (0..3).all(|i| app.main.chat.tool_open(i, "read_file")),
            "第二档把批里的卡全部展开（子折叠打得开）"
        );
        app.main.chat.toggle_latest_group();
        assert!(!app.main.chat.group_open(0, false), "第三档：收起整批");
    }

    /// 展开的批里，单击**任意一张子卡**（包括第一张）都展开它自己的结果。
    /// 组头是**另一行**，点击语义是开合整批——两者靠 group_click_rows 区分
    #[tokio::test]
    async fn click_inside_open_batch_toggles_that_card() {
        let mut app = test_app().await;
        for arg in ["a.md", "b.md"] {
            app.main.chat.push_entry(card(
                "read_file",
                arg,
                ToolCallStatus::Done,
                Some(Duration::from_millis(100)),
            ));
        }
        app.main.chat.toggle_latest_group(); // 摊开这一批
        let LogicalLines {
            lines,
            tool_targets,
            ..
        } = build_entries_lines(&app.main.chat, app.tick_frame, 80);
        let (_visual, offsets) = layout::wrap_lines_with_offsets(&lines, 80);
        app.main.chat.tool_click_rows = tool_targets
            .iter()
            .filter_map(|(li, ei)| offsets.get(*li).map(|r| (*r as u16, *ei)))
            .collect();

        let (row, idx) = *app
            .main
            .chat
            .tool_click_rows
            .iter()
            .find(|(_, ei)| *ei == 1)
            .expect("组内每张卡都应登记为可点行");
        assert!(!app.main.chat.tool_open(1, "read_file"), "子卡默认折叠");
        app.handle_tool_click(row);
        assert!(
            app.main.chat.tool_open(1, "read_file"),
            "单击子卡应展开它自己（idx={idx}, row={row}）"
        );
        assert!(app.main.chat.group_open(0, false), "整批仍然展开");
    }

    /// 单张卡不套组：组头只在 ≥2 张时出现（一张卡折成「🛠 1 次工具」是纯噪声）
    #[tokio::test]
    async fn single_tool_card_is_not_wrapped_in_a_group_header() {
        let mut app = test_app().await;
        app.main.chat.push_entry(card(
            "read_file",
            "a.md",
            ToolCallStatus::Done,
            Some(Duration::from_millis(100)),
        ));
        let rows = rows(&app.main.chat);
        assert!(rows.iter().all(|r| !r.contains("🛠")), "{rows:?}");
        assert!(rows[0].contains("Read"), "{rows:?}");
    }
}
