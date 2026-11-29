//! Screen — 整屏布局与渲染顺序（ui 层唯一入口）
//!
//! 布局职责划分（对标 Claude Code / CodeWhale）：
//!   顶部 1 行 → Header：你在哪 — wem + model + context%
//!   中间     → Chat：对话条目 + 流式文本 + 选区
//!   底部托盘 → 提问面板 / 排队区 / 输入框 / 执行单元条
//!
//! 底部托盘的每一块自报高度，交给 bands::stack 从底边往上堆叠（清单顺序即
//! 「从上到下」的显示顺序）——不再逐块手算 Rect。与 layout.rs 的分工：那边管
//! 「行级」（逻辑行 wrap 成视觉行），这边管「屏级」（终端怎么切块 + 渲染顺序 +
//! 浮层叠加）。配色统一走 theme。

use ratatui::{Frame, layout::Rect};

use crate::app::input::INPUT_FRAME_ROWS;
use crate::app::{App, ObserveTarget};
use crate::ui::base::selection;
use crate::ui::chat;
use crate::ui::chat::full_visual_of;
use crate::ui::chat::observe;
use crate::ui::overlay::approval;
use crate::ui::overlay::context_view;
use crate::ui::overlay::picker;
use crate::ui::overlay::question;
use crate::ui::shell::bands;
use crate::ui::shell::header;
use crate::ui::shell::input;
use crate::ui::shell::queue;
use crate::ui::shell::units;

/// Header 高度（1 行：猫图标 + 核心状态）
pub const HEADER_H: u16 = 1;

/// 执行单元条高度：固定两行（第一行 agent、第二行任务）。高度不随内容变化——
/// 任务出现/结束让条长高变矮，会把输入框整块上推下拉，打字时画面抖动；
/// 没有任务时第二行留空
const UNITS_H: u16 = 2;

/// 底部托盘的四块。字段即区块，取用时不再用字符串名回查——此前清单里写一遍
/// 名字、再按同一个字面量 find().expect() 取回来，名字有两份、拼错是运行期
/// panic，现在拼错是编译错误
struct Tray {
    queue: Rect,
    panel: Rect,
    input: Rect,
    units: Rect,
}

impl Tray {
    /// 入参是四块的自报高度，顺序固定 queue → panel → input → units（与
    /// bands::stack 的「从上到下」清单一致）。区块名只作 bands 的调试标签
    fn stack(area: Rect, heights: [u16; 4]) -> Self {
        let [queue_h, panel_h, input_h, units_h] = heights;
        let laid = bands::stack(
            area,
            &[
                ("queue", queue_h),
                ("panel", panel_h),
                ("input", input_h),
                ("units", units_h),
            ],
        );
        // bands::stack 对入参逐项返回（返回长度恒等于清单长度），四元解构不会
        // 失败；失败只可能是 bands 的契约变了，属编程错误而非运行期输入
        let [queue, panel, input, units] = laid.as_slice() else {
            unreachable!("bands::stack 对每个入参返回一块");
        };
        Self {
            queue: queue.area,
            panel: panel.area,
            input: input.area,
            units: units.area,
        }
    }
}

pub fn render(f: &mut Frame, app: &mut App) {
    let area = f.area();
    // 本帧光标落点由各视图写入（输入框 / 文档编辑器），这里先清空——
    // 没人写就是「本帧不给光标」。放在 landing 判断之前：启动页不写光标，
    // 先清可以避免把上一帧输入框的位置留给终端（光标与画面对不上）
    app.cursor_pos = None;
    if app.landing {
        picker::render_landing(f, app);
        return;
    }

    // 上下文是独立页面：直接绘制并返回，不为被完全遮住的对话区
    // 重复构建 Markdown、工具卡和滚动缓存。
    if app.context_view.open {
        context_view::render(f, &mut app.context_view);
        if app.picker.open {
            picker::render(f, app);
        }
        if app.agent.pending_permission_ctx.is_some() {
            approval::render_approval_modal(f, app, area);
        }
        return;
    }

    // 内容宽度（内容宽 = 终端宽 - 2：留 1 列行首缩进 + 1 列末尾缓冲）。这是
    // 唯一算它的地方——回写进 InputState，供输入框高度（本处）、渲染（ui::input）
    // 与 ↑/↓ 的视觉行导航共用，三处口径保证一致
    // 圆角框占左右各 1 列，行首再留 1 个空格：可折行宽度 = 终端宽 − 3
    app.input.wrap_width = area.width.saturating_sub(3) as usize;
    // 输入区高度随内容视觉行数自适应（+ 上下两条横线，max 终端的 1/4）。
    // 按视觉行而非逻辑行：一行很长的文本软换行后要占多行，高度得跟着长，否则
    // 折下去的部分被裁掉
    let input_h = (app.input.visual_rows().len() as u16 + INPUT_FRAME_ROWS)
        .min(area.height / 4)
        .max(3);

    // 审批挂起时输入区固定 3 行（两条横线 + 等待提示）。判据是数据（审批
    // 上下文在不在）——与 App::modal 同一份事实，phase 不再参与布局
    let input_h = if app.agent.pending_permission_ctx.is_some() {
        3
    } else {
        input_h
    };

    // 提问面板：ask_user 等待作答时，底部托盘换成提问面板（贴在底部、不盖
    // 历史——对标 Claude Code）。它顶替输入框的位置，历史到面板顶部为止。
    // 面板存续跟着 ctx 走（含「已作答待发」阶段）——ctx 在则面板在
    let question_active = app.agent.pending_question.is_some();
    let panel_h: u16 = if question_active {
        // 传整块 area（含宽度）：面板高度随选项描述与「其它」自由文本的折行数
        // 变化，布局要看宽度
        question::height(app, area)
    } else {
        0
    };
    // 排队区：提问期间归零（面板顶替）
    let queue_h: u16 = if question_active {
        0
    } else {
        queue::height(app)
    };

    // 底部托盘 = 一份「从上到下」的自报高度清单，由 bands 从底边往上统一分配
    // （不再逐块手算 Rect）。插拔一块只动这份清单；提问时输入框归零让位给面板
    let Tray {
        queue: queue_area,
        panel: panel_area,
        input: input_area,
        units: units_area,
    } = Tray::stack(
        area,
        [
            queue_h,
            panel_h,
            if question_active { 0 } else { input_h },
            UNITS_H,
        ],
    );
    let header_area = Rect {
        x: area.x,
        y: area.y,
        width: area.width,
        height: HEADER_H,
    };
    // 回写输入框区域：鼠标点击据此判断该聚焦输入还是让输入失焦（见 mouse_ops）
    app.input_area = input_area;
    // chat 底边 = 托盘最上面那个非空区块的顶边（历史照读到托盘为止）
    let chat_top = header_area.y + HEADER_H;
    let chat_bottom = if question_active {
        panel_area.y
    } else if queue_h > 0 {
        queue_area.y
    } else {
        input_area.y
    };
    let chat_area = Rect {
        x: area.x,
        y: chat_top,
        width: area.width,
        height: chat_bottom.saturating_sub(chat_top),
    };

    // ── 渲染顺序（从上到下）──

    header::render_header(f, header_area, app);
    // 执行单元条常驻（会话级状态）
    units::render(f, units_area, app);

    // 主区跟随观察目标：Main = 聊天流；子 agent / 任务 = 观察视图
    match app.units.observe {
        // chat 需回写滚动状态（auto_scroll 到底恢复 / offset clamp），故传 &mut
        ObserveTarget::Main => chat::render_in_area(f, app, chat_area),
        _ => observe::render(f, chat_area, app),
    }
    if question_active {
        // 提问中：底部只画提问面板（输入框让位，历史照读）
        question::render(f, panel_area, area.height, app);
    } else {
        if queue_h > 0 {
            queue::render(f, queue_area, app);
        }
        input::render(f, app, input_area);
    }
    // / 命令补全浮层（贴在输入框上方；输入可编辑且以 / 开头时显示——
    // 运行中也能用：回车执行的命令不该在看不见候选的情况下执行）
    if app.input_editable() && app.input.text.starts_with('/') {
        picker::render_commands(f, app, input_area);
    }

    // 浮层（会话选择 / 模型 / 帮助 / 配置）覆盖在最上层
    if app.picker.open {
        picker::render(f, app);
    }

    // 审批覆盖层：全屏卡片（覆盖在聊天区上方）。判据是审批上下文——
    // 与 App::modal / 输入框让位 / 面板提示同一份事实
    if app.agent.pending_permission_ctx.is_some() {
        approval::render_approval_modal(f, app, area);
    }

    // 选区高亮：跟随当前视图的滚动状态（主对话 / 子 agent 各一份 ChatView；
    // 后台任务视图是纯文本流，滚动与选区在 units.task_scrolls）。审批卡片
    // 显示时跳过
    if app.agent.pending_permission_ctx.is_none() {
        let scroll = match &app.units.observe {
            crate::app::ObserveTarget::Task(id) => app.units.task_scrolls.get(id),
            _ => app.active_view().map(|v| &v.scroll),
        };
        if let Some(scroll) = scroll {
            selection::apply_highlight(
                f.buffer_mut(),
                &scroll.selection,
                scroll.offset,
                scroll.chat_area,
            );
        }
    }
    // 待复制：从该视图的完整视觉行提取（低频操作，现场重建全量；
    // 跨窗口选中也能完整复制）
    let tick = app.tick_frame;
    if app.main.scroll.pending_copy {
        let w = app.main.scroll.chat_area.width as usize;
        let vis = full_visual_of(&mut app.main.chat, tick, w);
        app.main.scroll.copied_text =
            Some(selection::extract_text(&vis, &app.main.scroll.selection));
        app.main.scroll.pending_copy = false;
        // 复制即消费选区：留着的选区会让后面的 Ctrl+C 一直走「复制」分支，
        // 再也到不了中断（实拍「想打断，结果复制了一行」）
        app.main.scroll.selection.clear();
    }
    // 当前视图同理（主视图已在上面消费过，不会重复）
    if let Some(v) = app.active_view_mut()
        && v.scroll.pending_copy
    {
        let w = v.scroll.chat_area.width as usize;
        let vis = full_visual_of(&mut v.chat, tick, w);
        v.scroll.copied_text = Some(selection::extract_text(&vis, &v.scroll.selection));
        v.scroll.pending_copy = false;
        v.scroll.selection.clear();
    }
    // 任务视图：选中即复制——视觉行直接取自任务缓存（纯文本流，不需重建）
    if let crate::app::ObserveTarget::Task(id) = app.units.observe.clone()
        && let Some(state) = app.units.task_scrolls.get_mut(&id)
        && state.pending_copy
    {
        let vis = app.units.task_cache.visual().to_vec();
        state.copied_text = Some(selection::extract_text(&vis, &state.selection));
        state.pending_copy = false;
        state.selection.clear();
    }

    // 光标落帧：唯一的落点写在这里（谁在收键盘谁负责写 app.cursor_pos）。
    // 终端侧的实际落位在 run.rs——同步更新块之外，见那里的说明
    if let Some(pos) = app.cursor_pos {
        f.set_cursor_position(pos);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{AppPhase, ObserveTarget};
    use crate::tests::{CursorRecorder, test_app};

    /// 托盘四块按位置落到具名字段：贴底的永远是单元条，零高度的面板不占位。
    /// 此前四块靠字符串名回查（名字两份 + expect），改为字段后这条盯住
    /// 「高度清单顺序 = 字段顺序」这个契约
    #[test]
    fn tray_maps_band_heights_to_named_fields() {
        let area = Rect::new(0, 0, 80, 24);
        let tray = Tray::stack(area, [2, 0, 3, 1]);

        assert_eq!(tray.units.y + tray.units.height, 24, "单元条贴底");
        assert_eq!(
            tray.input.y + tray.input.height,
            tray.units.y,
            "输入框在条上"
        );
        assert_eq!(tray.panel.height, 0, "零高度区块不占位");
        assert_eq!(tray.panel.y, tray.queue.y + tray.queue.height);
        assert_eq!(tray.queue.y, 24 - 2 - 3 - 1, "队列在最上，其余从上往下");
    }

    /// 聚焦的输入框必须把光标交给终端——输入框有没有焦点，唯一的可见证据
    /// 就是它。用记录后端跑真实渲染管线：TestBackend 不记录光标指令，这一
    /// 条只有它能测
    #[tokio::test]
    async fn idle_chat_asks_terminal_for_cursor() {
        let mut app = test_app().await;
        app.input_focused = true;
        let mut terminal = ratatui::Terminal::new(CursorRecorder::new(80, 30)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let backend = terminal.backend();
        assert!(backend.visible(), "空闲时终端光标应可见");
        let pos = backend.show.expect("空闲时应给出光标位置");
        // 布局：header 1 + chat + 输入框 3 + 单元条 1
        assert!(pos.y >= 24, "光标应落在输入框行，实际 {pos:?}");
        assert_eq!(
            pos.x, 2,
            "空输入时光标在内容起始列（左边框 + 行首缩进）: {pos:?}"
        );
    }

    /// 观察子 agent 时输入框照旧可编辑（输入发给它），聚焦时光标不能丢
    #[tokio::test]
    async fn observe_view_keeps_input_cursor() {
        let mut app = test_app().await;
        app.input_focused = true;
        app.units.set_observe(ObserveTarget::Sub("s1".into()));
        let mut terminal = ratatui::Terminal::new(CursorRecorder::new(80, 30)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        assert!(
            terminal.backend().visible(),
            "观察子 agent 时输入框仍有焦点"
        );
    }

    /// 观察任务时输入框只读（任务不是可对话实体）：不给光标，键也不进输入区
    #[tokio::test]
    async fn task_view_hides_input_cursor() {
        let mut app = test_app().await;
        app.input_focused = true;
        app.units.set_observe(ObserveTarget::Task("t1".into()));
        let mut terminal = ratatui::Terminal::new(CursorRecorder::new(80, 30)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        assert!(
            !terminal.backend().visible(),
            "任务视图只读，不该给输入光标"
        );
    }

    /// 默认失焦：不给出输入光标（光标是焦点的可见证据）；光标只在聚焦时给
    #[tokio::test]
    async fn blurred_input_hides_cursor() {
        let mut app = test_app().await;
        assert!(!app.input_focused, "默认应失焦启动");
        let mut terminal = ratatui::Terminal::new(CursorRecorder::new(80, 30)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        assert!(
            !terminal.backend().visible(),
            "失焦（默认态）不该给输入光标"
        );
    }

    /// 审批挂起时输入框不可编辑：此时终端光标应隐藏（按键归审批卡）。
    /// 挂起的事实源是审批上下文（App::modal 同一判据），phase 同步为之
    #[tokio::test]
    async fn approval_hides_input_cursor() {
        let mut app = test_app().await;
        app.phase = AppPhase::WaitingPermission;
        app.agent.pending_permission_ctx = Some(crate::app::PendingPermissionCtx::new(
            "shell_exec".into(),
            serde_json::json!({}),
            "需要确认".into(),
            wem_protocol::wire::agent::permission::DecisionReason::Default,
            vec![],
        ));
        let mut terminal = ratatui::Terminal::new(CursorRecorder::new(80, 30)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        assert!(!terminal.backend().visible(), "审批挂起时不该给输入光标");
    }

    /// 有内容时：光标落在键入位置（行首缩进之后、光标列处）
    #[tokio::test]
    async fn cursor_tracks_typed_column() {
        let mut app = test_app().await;
        app.input.text = "你好".into();
        app.input.cursor = app.input.text.len();
        let mut terminal = ratatui::Terminal::new(CursorRecorder::new(80, 30)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let pos = terminal.backend().show.expect("应给出光标位置");
        assert_eq!(
            pos.x,
            2 + 4,
            "两个汉字各占 2 列，光标在其后（左边框 + 行首缩进之后）: {pos:?}"
        );
    }

    /// 超长单行软换行：内容折到下一视觉行，光标跟随（不再横向滚动）。
    /// 40 列终端 → 可折行宽度 37（圆角框左右各 1 列 + 行首缩进 1）：
    /// 50 个 ASCII 折成 37 + 13 两行，光标落在第 2 视觉行第 13 列
    #[tokio::test]
    async fn long_line_soft_wraps_and_cursor_follows() {
        let mut app = test_app().await;
        app.input.text = "a".repeat(50);
        app.input.cursor = app.input.text.len();
        let mut terminal = ratatui::Terminal::new(CursorRecorder::new(40, 30)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let pos = terminal.backend().show.expect("应给出光标位置");
        // 输入框 4 行（上横线 + 2 视觉行 + 下横线）压在单元条（固定 2 行，
        // y=28..30）上方 → 第 1 视觉行在 y=25、第 2 在 y=26；
        // 列 = 左边框 1 + 行首缩进 1 + 行内 13（50-37）
        assert_eq!(pos.y, 26, "光标应折到第 2 视觉行: {pos:?}");
        assert_eq!(pos.x, 2 + 13, "第 2 视觉行行内第 13 列: {pos:?}");
    }

    /// ask_user 提问面板贴在底部：历史行仍可见且在其上方（不再是盖住
    /// 中间历史的全屏弹窗）
    #[tokio::test]
    async fn question_panel_sits_below_history() {
        use crate::app::ChatEntry;
        use crate::app::root::agent_comm::PendingQuestionCtx;
        use wem_protocol::wire::agent::event::{QuestionOption, UserQuestion};

        let mut app = test_app().await;
        app.main.chat.push_entry(ChatEntry::UserMessage {
            text: "HISTORY-ROW-MARKER".into(),
        });
        app.agent.pending_question = Some(PendingQuestionCtx {
            questions: vec![UserQuestion {
                id: "scope".into(),
                header: "范围".into(),
                question: "选哪个范围".into(),
                detail: None,
                options: vec![
                    QuestionOption {
                        label: "全部".into(),
                        description: String::new(),
                    },
                    QuestionOption {
                        label: "部分".into(),
                        description: String::new(),
                    },
                ],
                multi_select: false,
            }],
            current: 0,
            cursor: 0,
            selected: vec![Vec::new()],
            custom: vec![None],
            typing: false,
            auto_resolution_ms: None,
            auto_resolve_at: None,
            interacted: false,
            submitted: None,
            confirm_armed: false,
        });
        app.phase = AppPhase::WaitingQuestion;

        let backend = ratatui::backend::TestBackend::new(60, 24);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let buf = terminal.backend().buffer();
        // 逐行取文本（宽字符续格是空格，压平空白），定位两处文本所在行
        let rows: Vec<String> = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .filter(|s| !s.is_empty())
                    .collect::<String>()
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect::<String>()
            })
            .collect();
        let hist = rows
            .iter()
            .position(|r| r.contains("HISTORY-ROW-MARKER"))
            .expect("历史行应仍可见（面板在底部，不盖历史）");
        let qrow = rows
            .iter()
            .position(|r| r.contains("选哪个范围"))
            .expect("提问问题应可见");
        // 选项也必须真渲染出来（曾因 render 用面板高度而非整屏高度算布局，
        // 选项预算被压成 0，只剩问题行）
        assert!(
            rows.iter().any(|r| r.contains("全部")),
            "选项 1 应可见: {rows:?}"
        );
        assert!(
            rows.iter().any(|r| r.contains("部分")),
            "选项 2 应可见: {rows:?}"
        );
        assert!(
            hist < qrow,
            "历史行在提问面板上方: hist={hist} question={qrow}"
        );
        assert!(qrow > buf.area.height as usize / 2, "提问面板应落在下半屏");
    }

    /// 「其它」自由文本输入态：真实终端光标落在光标所在位置（IME 预编辑窗口
    /// 的锚点——不给光标输入法就浮错位），且长文本软折行不被截断（刚敲的字在屏上）
    #[tokio::test]
    async fn question_free_text_cursor_and_wrap() {
        use crate::app::root::agent_comm::{FreeText, PendingQuestionCtx};
        use wem_protocol::wire::agent::event::{QuestionOption, UserQuestion};

        let mut app = test_app().await;
        let mut free = FreeText::new();
        free.text = format!("{}END", "x".repeat(30));
        free.move_to_end();
        app.agent.pending_question = Some(PendingQuestionCtx {
            questions: vec![UserQuestion {
                id: "q".into(),
                header: "范围".into(),
                question: "选哪个".into(),
                detail: None,
                options: vec![
                    QuestionOption {
                        label: "全部".into(),
                        description: String::new(),
                    },
                    QuestionOption {
                        label: "部分".into(),
                        description: String::new(),
                    },
                ],
                multi_select: false,
            }],
            current: 0,
            cursor: 2, // 「其它」项（2 选项 → 下标 2）
            selected: vec![Vec::new()],
            custom: vec![Some(free)],
            typing: true,
            auto_resolution_ms: None,
            auto_resolve_at: None,
            interacted: true,
            submitted: None,
            confirm_armed: false,
        });
        app.phase = AppPhase::WaitingQuestion;

        // 光标：输入态给真实光标，落在下半屏的提问面板内
        let mut term = ratatui::Terminal::new(CursorRecorder::new(30, 24)).unwrap();
        term.draw(|f| render(f, &mut app)).unwrap();
        let backend = term.backend();
        assert!(backend.visible(), "输入态应给真实光标（IME 锚点）");
        let pos = backend.show.expect("输入态应给出光标位置");
        assert!(pos.y > 12, "光标落在下半屏的提问面板内: {pos:?}");

        // 内容：长文本折行后尾部可见（此前单行 truncate 把末尾截掉）
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(30, 24)).unwrap();
        term.draw(|f| render(f, &mut app)).unwrap();
        let buf = term.backend().buffer();
        let rows: Vec<String> = (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .collect::<String>()
            })
            .collect();
        assert!(
            rows.iter().any(|r| r.contains("END")),
            "长自由文本折行后尾部应可见: {rows:?}"
        );
    }

    /// 性能探针（手动跑）：长对话下「打字帧」的渲染耗时——打字不改对话内容，
    /// 布局缓存应命中，每帧只重画可见窗口。跑法：
    /// cargo test -p wem-tui typing_frame_cost -- --ignored --nocapture
    #[tokio::test]
    #[ignore]
    async fn typing_frame_cost() {
        use crate::app::ChatEntry;
        let mut app = test_app().await;
        // 400 条（用户 + 助手）长对话，正文带 markdown、思考带长文
        for i in 0..200 {
            app.main.chat.push_entry(ChatEntry::UserMessage {
                text: format!("第 {i} 个问题，帮我看看这段代码有没有问题"),
            });
            app.main.chat.push_entry(ChatEntry::AssistantText {
                text: format!("## 小节 {i}\n\n这是回复正文，含 `code`、列表与段落。\n\n- 一\n- 二\n- 三\n\n{}", "正文内容。".repeat(20)),
                thinking: Some("思考内容，逐条推理。".repeat(30)),
                parsed: std::cell::OnceCell::new(),
            });
        }
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        // 预热：首次 draw 填布局缓存（cache miss 全量重建）
        term.draw(|f| render(f, &mut app)).unwrap();

        // 打字帧：每次只动输入框（对话不变，缓存应命中）
        let n = 300u32;
        let t0 = std::time::Instant::now();
        for _ in 0..n {
            app.input.text.push('x');
            app.input.cursor = app.input.text.len();
            term.draw(|f| render(f, &mut app)).unwrap();
        }
        let hit_ms = t0.elapsed().as_secs_f64() * 1000.0 / n as f64;

        // 对照：缓存未命中帧（内容版本每帧变，全量重建 + wrap）
        let t1 = std::time::Instant::now();
        for _ in 0..n {
            app.main
                .chat
                .push_entry(ChatEntry::SystemInfo { text: "x".into() });
            term.draw(|f| render(f, &mut app)).unwrap();
        }
        let miss_ms = t1.elapsed().as_secs_f64() * 1000.0 / n as f64;

        println!(
            "对话 {} 条 | 打字帧(缓存命中) {hit_ms:.2} ms | 重建帧(缓存未命中) {miss_ms:.2} ms",
            app.main.chat.entries.len()
        );
    }

    /// 列表流式的稳定前缀探针：每项之首都是块边界，committed 应随每项推进——
    /// 只认空行时整串列表没有边界，每帧全量重解析。
    /// cargo test -p wem-tui streaming_list_prefix -- --ignored --nocapture
    #[tokio::test]
    #[ignore]
    async fn streaming_list_prefix_cost() {
        let mut app = test_app().await;
        app.phase = AppPhase::Streaming;
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
        term.draw(|f| render(f, &mut app)).unwrap();
        let chunk = "- 这是一条列表项，中文内容，测试每帧成本。\n";
        let (mut worst, mut total, mut n) = (0f64, 0f64, 0u32);
        while app.main.chat.streaming_text.len() < 64 * 1024 {
            app.main.chat.streaming_text.push_str(chunk);
            let t = std::time::Instant::now();
            term.draw(|f| render(f, &mut app)).unwrap();
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            worst = worst.max(ms);
            total += ms;
            n += 1;
        }
        println!(
            "[L] 流式列表 64KB: 平均 {:.2} ms 最坏 {:.2} ms",
            total / n as f64,
            worst
        );
    }

    /// 临时性能扫描（多场景）。cargo test -p wem-tui perf_sweep -- --ignored --nocapture
    #[tokio::test]
    #[ignore]
    async fn perf_sweep() {
        use crate::app::{ChatEntry, ToolCallStatus};
        use std::time::Instant;

        // ── 场景 A：流式正文（无代码块）逐帧成本 ──
        {
            let mut app = test_app().await;
            app.phase = AppPhase::Streaming;
            let mut term =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
            term.draw(|f| render(f, &mut app)).unwrap();
            let chunk = "这是一段流式正文，中文与 `code` 混排，测试每帧重解析成本。".repeat(2);
            let (mut worst, mut total, mut n) = (0f64, 0f64, 0u32);
            while app.main.chat.streaming_text.len() < 64 * 1024 {
                app.main.chat.streaming_text.push_str(&chunk);
                let t = Instant::now();
                term.draw(|f| render(f, &mut app)).unwrap();
                let ms = t.elapsed().as_secs_f64() * 1000.0;
                worst = worst.max(ms);
                total += ms;
                n += 1;
            }
            println!(
                "[A] 流式正文 无代码块: 平均 {:.2} ms 最坏 {:.2} ms",
                total / n as f64,
                worst
            );
        }

        // ── 场景 B：流式正文 = 开着的代码围栏 ──
        {
            let mut app = test_app().await;
            app.phase = AppPhase::Streaming;
            app.main
                .chat
                .streaming_text
                .push_str("```rust\nfn main() {\n");
            let mut term =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
            term.draw(|f| render(f, &mut app)).unwrap();
            let chunk = "    let x = compute_something_interesting(42);\n".repeat(2);
            let (mut worst, mut total, mut n) = (0f64, 0f64, 0u32);
            while app.main.chat.streaming_text.len() < 64 * 1024 {
                app.main.chat.streaming_text.push_str(&chunk);
                let t = Instant::now();
                term.draw(|f| render(f, &mut app)).unwrap();
                let ms = t.elapsed().as_secs_f64() * 1000.0;
                worst = worst.max(ms);
                total += ms;
                n += 1;
            }
            println!(
                "[B] 流式代码围栏: 平均 {:.2} ms 最坏 {:.2} ms",
                total / n as f64,
                worst
            );
        }

        // ── 场景 C：长对话 + 运行中工具（每秒重建一次）──
        {
            let mut app = test_app().await;
            for i in 0..1000 {
                app.main.chat.push_entry(ChatEntry::UserMessage {
                    text: format!("问题 {i}"),
                });
                app.main.chat.push_entry(ChatEntry::AssistantText {
                    text: format!(
                        "## 小节 {i}\n\n回复正文，含 `code`、列表与段落。\n\n- 一\n- 二\n\n{}",
                        "正文。".repeat(20)
                    ),
                    thinking: Some("思考。".repeat(20)),
                    parsed: std::cell::OnceCell::new(),
                });
                app.main.chat.push_entry(ChatEntry::ToolCard {
                    id: format!("t{i}"),
                    name: "read_file".into(),
                    args_summary: "{}".into(),
                    status: if i == 999 {
                        ToolCallStatus::Running
                    } else {
                        ToolCallStatus::Done
                    },
                    result: None,
                    summary: None,
                    progress: None,
                    started: Instant::now(),
                    duration: None,
                });
            }
            let mut term =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
            term.draw(|f| render(f, &mut app)).unwrap();
            // 重建帧：版本变（每秒一次）
            let t = Instant::now();
            for _ in 0..20 {
                app.main
                    .chat
                    .push_entry(ChatEntry::SystemInfo { text: "x".into() });
                term.draw(|f| render(f, &mut app)).unwrap();
            }
            let rebuild = t.elapsed().as_secs_f64() * 1000.0 / 20.0;
            // 动画帧：spinner 拍（缓存应命中，仅补字形）
            let t = Instant::now();
            for _ in 0..200 {
                app.tick_frame = app.tick_frame.wrapping_add(1);
                term.draw(|f| render(f, &mut app)).unwrap();
            }
            let anim = t.elapsed().as_secs_f64() * 1000.0 / 200.0;
            println!(
                "[C] 对话 {} 条(含工具卡): 重建帧 {:.2} ms 动画帧 {:.2} ms",
                app.main.chat.entries.len(),
                rebuild,
                anim
            );
        }

        // ── 场景 D：滚动帧（缓存命中，仅切窗口）──
        {
            let mut app = test_app().await;
            for i in 0..1000 {
                app.main.chat.push_entry(ChatEntry::UserMessage {
                    text: format!("问题 {i}"),
                });
                app.main.chat.push_entry(ChatEntry::AssistantText {
                    text: format!("回复 {i}\n\n{}", "正文。".repeat(30)),
                    thinking: None,
                    parsed: std::cell::OnceCell::new(),
                });
            }
            let mut term =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 40)).unwrap();
            term.draw(|f| render(f, &mut app)).unwrap();
            let t = Instant::now();
            for i in 0..400usize {
                app.main.scroll.auto_follow = false;
                app.main.scroll.offset = 3000 + i;
                term.draw(|f| render(f, &mut app)).unwrap();
            }
            let scroll = t.elapsed().as_secs_f64() * 1000.0 / 400.0;
            println!(
                "[D] 滚动帧(对话 {} 条): {:.2} ms",
                app.main.chat.entries.len(),
                scroll
            );
        }
    }
}
