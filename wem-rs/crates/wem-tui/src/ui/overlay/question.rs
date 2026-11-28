//! 提问区 — ask_user 的底部面板（逐题选择）
//!
//! 贴在输入框的位置（屏幕底部），不遮挡上方的对话历史（对标 Claude
//! Code：提问出现在底部、历史照读）。面板高度按内容定、上限约占屏 2/3，
//! 宽度铺满，选项多时按光标开窗。
//!
//! 对齐成熟 agent 的呈现：每题一个 header 徽标 + 问题 + 可选 detail（辅助
//! 文本）；选项之外自动追加一个「其它…」项（自由文本，模型不必写）；
//! 多选时选项带 [x]/[ ] 勾选标记；非阻塞提问显示自动解决倒计时。
//!
//! 「其它…」自由文本是可折行的输入位：按面板内容宽度软折行、面板随之
//! 长高，超出行数上限时开窗保光标可见。输入态把真实终端光标落在**光标所在
//! 位置**（不是恒在末尾）——左右移动 / 中间插入时 IME 的预编辑窗口都锚在它上。
//!
//! 交互见 key_handling::handle_question_key。

use crate::app::App;
use crate::app::input::wrap_rows;
use crate::ui::base::text::{fill_bg, fmt_elapsed, truncate_width};
use crate::ui::base::theme;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};

/// 「其它…」项前缀「 ✎ 其它… 」的显示宽度：自由文本折行续行缩进到此列，
/// 光标列也从这一列起算
const OTHER_PREFIX_W: usize = 9;

/// 「其它」自由文本的折行宽度（内容宽 - 前缀）。渲染折行、面板高度、↑/↓ 跨行
/// 三处共用同一个数——screen 按整屏宽算出后回写进编辑位，键处理按它上下移动
pub fn free_text_width(area: Rect) -> usize {
    (area.width.saturating_sub(4) as usize)
        .saturating_sub(OTHER_PREFIX_W)
        .max(1)
}

/// 面板布局：总高度 + 列表区可见行数 + 是否溢出
struct Panel {
    height: u16,
    shown: usize,
    overflow: bool,
}

/// 选项标签色：光标行加粗（配整行浅色底），其余正文色
fn option_style(at_cursor: bool) -> Style {
    if at_cursor {
        Style::default()
            .fg(theme::text())
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme::text())
    }
}

/// detail 行是否真的会渲染（空白串不占行）——布局与渲染共用同一判据，否则
/// 布局会为一个不渲染的 detail 预留行，面板底部多出一条空行
fn has_detail(q: &wem_protocol::wire::agent::event::UserQuestion) -> bool {
    q.detail.as_ref().is_some_and(|d| !d.trim().is_empty())
}

/// 面板布局计算：固定行（上下边框 2 + 问题 1 + 提示 1 + 可选 detail 1）+
/// 列表区行（选项各 1 行 +「其它」自由文本 other_lines 行；必要时留 1 行溢出
/// 提示）。上限 = 屏高 2/3
fn compute_layout(area_h: u16, n_opts: usize, other_lines: usize, has_detail: bool) -> Panel {
    let fixed: u16 = 4 + has_detail as u16;
    let max_h = (area_h * 2 / 3).min(area_h);
    let budget = max_h.saturating_sub(fixed) as usize;
    let total = n_opts + other_lines;
    let (shown, overflow) = if total <= budget {
        (total, false)
    } else {
        // 留 1 行给溢出提示；预算为 0（极小终端）时不强塞
        (budget.saturating_sub(1), true)
    };
    let mut height = fixed + shown as u16;
    if overflow {
        height += 1;
    }
    Panel {
        height: height.min(area_h),
        shown,
        overflow,
    }
}

/// 当前题的面板尺寸（height 与 render 同源）。area 的高度按整屏算——布局
/// 拿面板自身高度去算会把选项预算压成 0、只剩问题行（曾因此看不到选项）
fn panel_metrics(
    app: &App,
    area: Rect,
) -> Option<(Panel, &wem_protocol::wire::agent::event::UserQuestion)> {
    let q = app.agent.pending_question.as_ref()?;
    let question = q.questions.get(q.current)?;
    let other_lines = if q.typing {
        let text = q
            .custom
            .get(q.current)
            .and_then(|c| c.as_ref())
            .map(|f| f.text.as_str())
            .unwrap_or("");
        wrap_rows(text, free_text_width(area)).len()
    } else {
        1
    };
    let p = compute_layout(
        area.height,
        question.options.len(),
        other_lines,
        has_detail(question),
    );
    Some((p, question))
}

/// 底部面板高度（screen 分配这一块；输入框在此期间让位）
pub fn height(app: &App, area: Rect) -> u16 {
    panel_metrics(app, area).map(|(p, _)| p.height).unwrap_or(0)
}

/// 渲染提问底部面板（由 screen 在 WaitingQuestion 阶段调，区域在底部）。
/// full_h 是整屏高度（布局与 height() 同源，见 panel_metrics 的说明）
pub fn render(f: &mut Frame, area: Rect, full_h: u16, app: &mut App) {
    if area.height == 0 {
        return;
    }
    // 折行宽度回写到当前题的编辑位（与 screen 回写 input.wrap_width 同口径）：
    // ↑/↓ 跨行导航与渲染共用这一个宽度，两处才不会各折各的
    let text_w = free_text_width(area);
    if let Some(q) = app.agent.pending_question.as_mut() {
        let cur = q.current;
        if let Some(Some(ft)) = q.custom.get_mut(cur) {
            ft.wrap_w = text_w;
        }
    }
    let content_w = area.width.saturating_sub(4) as usize;

    // 行构建全部在只读借用里完成，光标落点一并算出；出作用域后再写回
    // app.cursor_pos（输入态才给——IME 预编辑窗口锚在真实光标上）
    let (title, lines, cursor) = {
        let full = Rect {
            height: full_h,
            ..area
        };
        let Some((panel, question)) = panel_metrics(app, full) else {
            return;
        };
        let q = app
            .agent
            .pending_question
            .as_ref()
            .expect("panel_metrics 已确认存在");
        let n_opts = question.options.len();
        let typing = q.typing;
        // 未答题数：标题与「再次提交」键位行都要报它——还有题没答时用户看不出来，
        // 容易把半份答案发出去
        let unanswered = q.unanswered_count();
        let free = q.custom.get(q.current).and_then(|c| c.as_ref());
        let text = free.map(|f| f.text.as_str()).unwrap_or("");
        // 折行分段与光标落点都取自编辑位（wrap_w 已在本函数开头写好）
        let segs = if typing {
            free.map(|f| f.segments()).unwrap_or_default()
        } else {
            Vec::new()
        };
        let (cursor_seg, cursor_col) = free
            .filter(|_| typing)
            .map(|f| f.cursor_cell())
            .unwrap_or((0, 0));
        let other_lines = if typing { segs.len() } else { 1 };
        let total = n_opts + other_lines;

        let mut lines: Vec<Line<'static>> = Vec::new();
        // 问题行：header 作淡色标签（不再是整块 accent 底色——大色块是界面里
        // 最吵的东西），问题正文色，多选提示压到 subtle
        let mut head = vec![
            Span::styled(
                format!(" {} ", question.header),
                Style::default()
                    .fg(theme::accent())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
            Span::styled(
                truncate_width(&question.question, content_w.saturating_sub(3)),
                Style::default().fg(theme::text()),
            ),
        ];
        if question.multi_select {
            head.push(Span::styled(
                "（可多选）",
                Style::default().fg(theme::subtle()),
            ));
            // 多选没有「当前项即答案」这层暗示，勾了几项必须看得见
            let picked = q.selected.get(q.current).map_or(0, |s| s.len());
            if picked > 0 {
                head.push(Span::styled(
                    format!(" 已选 {picked} 项"),
                    Style::default().fg(theme::accent()),
                ));
            }
        }
        lines.push(Line::from(head));

        // 辅助文本（detail）：dim 斜体，缩进在问题下
        if has_detail(question) {
            let detail = question.detail.as_deref().unwrap_or("");
            lines.push(Line::from(Span::styled(
                format!("   {}", truncate_width(detail, content_w.saturating_sub(3))),
                Style::default()
                    .fg(theme::subtle())
                    .add_modifier(Modifier::ITALIC),
            )));
        }

        // 列表区开窗：把光标所在内容行钳进 [start, start+shown)。输入态光标落在
        // 「其它」块的第 cursor_seg 折行上，保证正在编辑的那一行可见
        let shown = panel.shown;
        let cursor_line = if q.cursor < n_opts {
            q.cursor
        } else if typing {
            n_opts + cursor_seg
        } else {
            n_opts
        };
        let start = if total <= shown || shown == 0 {
            0
        } else {
            (cursor_line + 1).saturating_sub(shown).min(total - shown)
        };

        let selected = q.selected.get(q.current).cloned().unwrap_or_default();
        let mut cursor_pos: Option<(u16, u16)> = None;

        for line in start..(start + shown).min(total) {
            if line < n_opts {
                // 选项行：左缘 ▸ 标光标（单选用）、☑/☐ 标勾选态（多选用）；
                // 序号右对齐成两列（十项以上也对得齐）压暗，标签正文色
                let opt = &question.options[line];
                let at_cursor = line == q.cursor;
                let mut spans = vec![if !question.multi_select && at_cursor {
                    Span::styled(" ▸ ", Style::default().fg(theme::accent()))
                } else {
                    Span::raw("   ")
                }];
                if question.multi_select {
                    spans.push(if selected.contains(&line) {
                        Span::styled("☑ ", Style::default().fg(theme::accent()))
                    } else {
                        Span::styled("☐ ", Style::default().fg(theme::subtle()))
                    });
                }
                spans.push(Span::styled(
                    format!("{:>2}  ", line + 1),
                    Style::default().fg(theme::subtle()),
                ));
                spans.push(Span::styled(opt.label.clone(), option_style(at_cursor)));
                if !opt.description.is_empty() {
                    let used: usize = spans.iter().map(|s| s.width()).sum();
                    let budget = content_w.saturating_sub(used + 2).max(8);
                    spans.push(Span::styled(
                        format!("  {}", truncate_width(&opt.description, budget)),
                        Style::default().fg(if at_cursor {
                            theme::inactive()
                        } else {
                            theme::subtle()
                        }),
                    ));
                }
                let mut l = Line::from(spans);
                if at_cursor {
                    fill_bg(&mut l, area.width as usize, theme::surface_raised());
                }
                lines.push(l);
            } else {
                // 「其它…」项
                let sub = line - n_opts;
                // 上方还有被省略的行（块被开窗截头）：首行前端加省略号
                let hidden_above = line == start && start > n_opts;
                if typing {
                    // 输入态：逐折行渲染。首行前缀「 ✎ 其它… 」，续行缩进到
                    // 文本列；光标所在段落真实终端光标（见下方 cursor_pos）
                    let mut spans = Vec::new();
                    spans.push(if sub == 0 {
                        Span::styled(" ✎ 其它… ".to_string(), option_style(true))
                    } else if hidden_above {
                        // 缩进末位换成省略号：占位同宽，文本仍对齐到文本列
                        Span::styled(
                            "        …".to_string(),
                            Style::default().fg(theme::subtle()),
                        )
                    } else {
                        Span::raw(" ".repeat(OTHER_PREFIX_W))
                    });
                    let (s, e) = segs[sub];
                    spans.push(Span::styled(
                        text[s..e].to_string(),
                        Style::default()
                            .fg(theme::select_fg())
                            .add_modifier(Modifier::BOLD),
                    ));
                    // 光标所在段：真实光标落在「前缀 + 段内显示列」处
                    if sub == cursor_seg {
                        let x = area.x + (OTHER_PREFIX_W + cursor_col) as u16;
                        let y = area.y + 1 + lines.len() as u16;
                        cursor_pos = Some((x, y));
                    }
                    lines.push(Line::from(spans));
                } else {
                    // 选项态：1 行预览（光标行浅色底；有内容则尾部预览）
                    let at_cursor = q.cursor == n_opts;
                    let mut spans = vec![
                        if at_cursor {
                            Span::styled(" ▸ ", Style::default().fg(theme::accent()))
                        } else {
                            Span::raw("   ")
                        },
                        Span::styled(
                            "✎ 其它…",
                            Style::default()
                                .fg(if at_cursor {
                                    theme::text()
                                } else {
                                    theme::inactive()
                                })
                                .add_modifier(if at_cursor {
                                    Modifier::BOLD
                                } else {
                                    Modifier::empty()
                                }),
                        ),
                    ];
                    if !text.is_empty() {
                        spans.push(Span::styled(
                            format!(" {}", truncate_width(text, text_w)),
                            Style::default().fg(theme::subtle()),
                        ));
                    }
                    let mut l = Line::from(spans);
                    if at_cursor {
                        fill_bg(&mut l, area.width as usize, theme::surface_raised());
                    }
                    lines.push(l);
                }
            }
        }
        if panel.overflow {
            lines.push(Line::from(Span::styled(
                // 项数 = 选项 + 「其它」那一项（不含「其它」折成的多行）
                format!(" … 共 {} 项，当前第 {} 项", n_opts + 1, q.cursor + 1),
                Style::default().fg(theme::subtle()),
            )));
        }

        // 键位行（与提示表同源）：已作答待发时只报「正在提交」；输入态给
        // 「回车提交 / Esc 返回」，选项态给选择 / 确认 / 跳过（多选补勾选）；
        // 末尾按需接自动解决倒计时
        let mut hint: Vec<Span> = Vec::new();
        let mut push = |key: &str, desc: &str, color: ratatui::style::Color| {
            if !hint.is_empty() {
                hint.push(Span::styled("  ", Style::default().fg(theme::text())));
            }
            hint.push(Span::styled(
                format!(" {key}"),
                Style::default().fg(color).add_modifier(Modifier::BOLD),
            ));
            hint.push(Span::styled(
                format!(" {desc}"),
                Style::default().fg(theme::subtle()),
            ));
        };
        if q.submitted.is_some() {
            // 面板存续到发送完成（成功才消失、失败退回作答态）；这期间不接受编辑
            hint.push(Span::styled(
                " 正在提交…",
                Style::default()
                    .fg(theme::warning())
                    .add_modifier(Modifier::BOLD),
            ));
        } else if q.confirm_armed {
            // 最后一题按过一次 Enter：答案已锁定，再按一次才发出去；还有题没答就在
            // 键位说明里报数，别让用户以为这就是全部答案
            let desc = if unanswered > 0 {
                format!("再次提交（{unanswered} 题未答）")
            } else {
                "再次提交".to_string()
            };
            push("Enter", &desc, theme::success());
            let (k, d) = crate::ui::shell::hints::QUESTION_BACK;
            push(k, d, theme::error());
        } else if typing {
            let (k, d) = crate::ui::shell::hints::QUESTION_EDIT;
            push(k, d, theme::accent());
            let (k, d) = crate::ui::shell::hints::QUESTION_SUBMIT;
            push(k, d, theme::success());
            let (k, d) = crate::ui::shell::hints::QUESTION_BACK;
            push(k, d, theme::error());
        } else {
            let (k1, d1) = crate::ui::shell::hints::QUESTION_SELECT;
            push(k1, d1, theme::accent());
            if question.multi_select {
                let (k, d) = crate::ui::shell::hints::QUESTION_TOGGLE;
                push(k, d, theme::accent());
            }
            if q.questions.len() > 1 {
                let (k, d) = crate::ui::shell::hints::QUESTION_SWITCH;
                push(k, d, theme::accent());
            }
            let (k2, d2) = crate::ui::shell::hints::QUESTION_CONFIRM;
            push(k2, d2, theme::success());
            let (k3, d3) = crate::ui::shell::hints::QUESTION_SKIP;
            push(k3, d3, theme::error());
        }
        lines.push(Line::from(hint));

        // 顶部标题给「问题进度 + 自动解决倒计时」；倒计时放在标题而不是键位行，
        // 键位行只讲操作。上下两条细线（与输入框同款），面板贴底部
        let countdown = q
            .auto_resolve_at
            .filter(|_| !q.interacted)
            .and_then(|at| at.checked_duration_since(std::time::Instant::now()))
            .map(|rem| format!(" · ⏳ {} 后自动继续", fmt_countdown(rem)))
            .unwrap_or_default();
        // 未答题数只报给用户看，k=0 不占位
        let unanswered_note = if unanswered > 0 {
            format!(" · 未答 {unanswered}")
        } else {
            String::new()
        };
        let title = Line::from(Span::styled(
            format!(
                " 提问 · 第 {}/{} 问{unanswered_note}{countdown} ",
                q.current + 1,
                q.questions.len()
            ),
            Style::default()
                .fg(theme::accent())
                .add_modifier(Modifier::BOLD),
        ));
        (title, lines, cursor_pos)
    };

    let block = Block::default()
        .title(title)
        .borders(Borders::TOP | Borders::BOTTOM)
        .border_style(Style::default().fg(theme::subtle()));
    f.render_widget(Paragraph::new(lines).block(block), area);

    // 输入态给真实终端光标（钳到面板内，防越界）
    if let Some((x, y)) = cursor {
        let x = x.min(area.x + area.width.saturating_sub(1));
        let y = y.min(area.y + area.height.saturating_sub(1));
        app.cursor_pos = Some((x, y));
    }
}

/// 倒计时：剩余时间向上取整到秒（不足 1 秒也要说「1s」，不能说「0s 后继续」），
/// 取整后交给工具卡同一份短格式——同一个量只有一种写法
fn fmt_countdown(d: std::time::Duration) -> String {
    let secs = d.as_secs().saturating_add(u64::from(d.subsec_nanos() > 0));
    fmt_elapsed(std::time::Duration::from_secs(secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 布局：少量选项全展开；多选项开窗 + 溢出提示；高度封顶 2/3 屏
    #[test]
    fn layout_expands_small_and_windows_large() {
        let few = compute_layout(40, 2, 1, false); // 2 选项 + 「其它」（1 行）
        assert!(!few.overflow);
        assert_eq!(few.shown, 3);
        assert_eq!(few.height, 7, "固定 4 + 3 列表项");

        let many = compute_layout(40, 30, 1, false);
        assert!(many.overflow, "31 项放不下");
        assert!(many.height <= 40 * 2 / 3, "高度封顶 2/3 屏");
        assert!(many.shown >= 1);
    }

    /// detail 多占一行；极小终端不越界
    #[test]
    fn layout_accounts_detail_and_fits() {
        let with_detail = compute_layout(40, 2, 1, true);
        assert_eq!(with_detail.height, 8, "固定 5（含 detail）+ 3 列表项");
        for h in 1..12u16 {
            let p = compute_layout(h, 6, 1, true);
            assert!(p.height <= h, "屏高 {h} 时面板高 {} 越界", p.height);
        }
    }

    /// 自由文本折行分段（字节区间）：短文本一段、长文本按显示宽度切、空文本一段
    #[test]
    fn free_text_wraps_by_display_width() {
        use crate::app::root::agent_comm::FreeText;
        let mk = |t: &str, w: usize| FreeText {
            text: t.into(),
            cursor: t.len(),
            wrap_w: w,
        };
        assert_eq!(mk("short", 11).segments(), vec![(0, 5)], "装得下：一段");
        assert_eq!(
            mk("abcdefghijklmnop", 11).segments(),
            vec![(0, 11), (11, 16)],
            "宽 11 折成两段"
        );
        assert_eq!(mk("", 11).segments(), vec![(0, 0)], "空文本占一段");
        // 中文占 2 列：11 列容 5 个汉字（10 列），第 6 个折行
        assert_eq!(
            mk("一二三四五六", 11).segments(),
            vec![(0, 15), (15, 18)],
            "中文按显示宽度折"
        );
    }

    /// 自由文本折行后「其它」块占多行，面板随之长高（不截断整段）
    #[test]
    fn other_block_grows_panel() {
        let one = compute_layout(40, 2, 1, false);
        let three = compute_layout(40, 2, 3, false);
        assert_eq!(one.height, 7);
        assert_eq!(three.height, 9, "「其它」3 行 → 面板高 +2");
    }

    /// 选项行样式：多选勾选态用 ☑/☐（不再是 [x] 方括号），序号压暗、
    /// 描述保留在标签后
    #[tokio::test]
    async fn option_rows_use_check_marks_and_quiet_numbers() {
        use crate::app::root::agent_comm::PendingQuestionCtx;
        let mut app = crate::test_support::test_app().await;
        app.agent.pending_question = Some(PendingQuestionCtx {
            questions: vec![wem_protocol::wire::agent::event::UserQuestion {
                id: "q1".into(),
                header: "发布".into(),
                question: "提交范围？".into(),
                detail: None,
                options: vec![
                    wem_protocol::wire::agent::event::QuestionOption {
                        label: "全部".into(),
                        description: "含测试".into(),
                    },
                    wem_protocol::wire::agent::event::QuestionOption {
                        label: "只 TUI".into(),
                        description: String::new(),
                    },
                ],
                multi_select: true,
            }],
            current: 0,
            cursor: 1,
            selected: vec![vec![0]],
            custom: vec![None],
            typing: false,
            auto_resolution_ms: None,
            auto_resolve_at: None,
            interacted: true,
            submitted: None,
            confirm_armed: false,
        });

        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 12)).unwrap();
        term.draw(|f| render(f, Rect::new(0, 0, 60, 12), 12, &mut app))
            .unwrap();
        let buf = term.backend().buffer();
        let text: String = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        let flat: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(flat.contains("☑1全部"), "已勾选项: {flat}");
        assert!(flat.contains("☐2只TUI"), "未勾选项: {flat}");
        assert!(
            !flat.contains("[x]") && !flat.contains("[ ]"),
            "方括号勾选已换掉: {flat}"
        );
        assert!(flat.contains("含测试"), "描述保留: {flat}");
        assert!(flat.contains("发布"), "header 标签: {flat}");
    }

    /// 未答题数要露在标题和「再次提交」键位行上：还有题没答时用户不该以为
    /// 按下去的就是全部答案
    #[tokio::test]
    async fn unanswered_count_shows_in_title_and_submit_hint() {
        let mut app = crate::test_support::test_app().await;
        let mut ctx = crate::test_support::question_ctx(); // 两题都还没答
        ctx.current = 1;
        ctx.confirm_armed = true; // 最后一题按过一次 Enter → 键位行给「再次提交」
        app.agent.pending_question = Some(ctx);

        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 12)).unwrap();
        term.draw(|f| render(f, Rect::new(0, 0, 60, 12), 12, &mut app))
            .unwrap();
        let buf = term.backend().buffer();
        let flat: String = (0..buf.area.height)
            .flat_map(|y| (0..buf.area.width).map(move |x| (x, y)))
            .map(|(x, y)| buf[(x, y)].symbol())
            .collect::<String>()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        assert!(flat.contains("未答2"), "标题报未答题数: {flat}");
        assert!(
            flat.contains("再次提交（2题未答）"),
            "键位行报未答题数: {flat}"
        );
    }
}
