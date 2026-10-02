//! Screen — 整屏布局与渲染顺序（ui 层唯一入口）
//!
//! 布局职责划分（对标 Claude Code / CodeWhale）：
//!   顶部 1 行 → Header：你在哪 — wem + model + context% + git
//!   中间     → Chat：对话条目 + 流式文本 + 选区
//!   底部 N 行 → Input：多行输入框 + 光标 + 权限模式提示符 + placeholder
//!   底部 1 行 → Footer：你在干嘛 — mode chip + status + tokens + key hints
//!
//! 与 layout.rs 的分工：那边管「行级」（逻辑行 wrap 成视觉行），这边管
//! 「屏级」（终端怎么切成四块 + 各块渲染顺序 + 浮层叠加）。
//! 配色统一走 theme。

use ratatui::{Frame, layout::Rect};

use super::chat::full_visual_of;
use super::{
    approval, chat, docs, footer, header, input, observe, picker, plan, question, selection, units,
};
use crate::app::{App, AppPhase, AppView, ObserveTarget};

/// Header 高度（1 行：猫图标 + 核心状态）
pub const HEADER_H: u16 = 1;

/// Footer 高度（1 行状态栏）
pub const FOOTER_H: u16 = 1;

pub fn render(f: &mut Frame, app: &mut App) {
    let area = f.area();
    // 本帧光标落点由各视图写入（输入框 / 文档编辑器），这里先清空——
    // 没人写就是「本帧不给光标」
    app.cursor_pos = None;

    // 内容宽度（内容宽 = 终端宽 - 2：留 1 列行首缩进 + 1 列末尾缓冲）。这是
    // 唯一算它的地方——回写进 InputState，供输入框高度（本处）、渲染（ui::input）
    // 与 ↑/↓ 的视觉行导航共用，三处口径保证一致
    app.input.wrap_width = area.width.saturating_sub(2) as usize;
    // 输入区高度随内容**视觉行数**自适应（+2 = 上下两条横线，max 终端的 1/4）。
    // 按视觉行而非逻辑行：一行很长的文本软换行后要占多行，高度得跟着长，否则
    // 折下去的部分被裁掉
    let input_h = (app.input.visual_rows().len() as u16 + 2)
        .min(area.height / 4)
        .max(3);

    // 审批状态下输入区固定 3 行（两条横线 + 等待提示）
    let input_h = if app.phase == AppPhase::WaitingPermission {
        3
    } else {
        input_h
    };

    let header_area = Rect {
        x: area.x,
        y: area.y,
        width: area.width,
        height: HEADER_H,
    };
    let footer_area = Rect {
        x: area.x,
        y: area.y + area.height.saturating_sub(FOOTER_H),
        width: area.width,
        height: FOOTER_H,
    };
    // 执行单元条：常驻 1 行（输入框下方、footer 上方）
    let units_area = Rect {
        x: area.x,
        y: footer_area.y.saturating_sub(1),
        width: area.width,
        height: 1,
    };
    let input_area = Rect {
        x: area.x,
        y: units_area.y.saturating_sub(input_h),
        width: area.width,
        height: input_h,
    };
    // 计划行：有活跃计划时在输入框上方占 1 行（chat 相应缩 1 行）
    let plan_h: u16 = if app.plan.is_some() { 1 } else { 0 };
    let plan_area = Rect {
        x: area.x,
        y: input_area.y.saturating_sub(plan_h),
        width: area.width,
        height: plan_h,
    };
    let chat_area = Rect {
        x: area.x,
        y: area.y + HEADER_H,
        width: area.width,
        height: plan_area.y.saturating_sub(area.y + HEADER_H),
    };

    // ── 渲染顺序（从上到下）──

    header::render_header(f, header_area, app);
    // 执行单元条常驻（文档视图下也在——它是会话级状态，与视图域正交）
    units::render(f, units_area, app);

    // 文档视图：中间整块渲染文档浏览（无输入框，Tab/Esc 返回对话）
    if app.view == AppView::Docs {
        docs::render(f, app, chat_area);
        footer::render_footer(f, footer_area, app);
        return;
    }

    // 主区跟随观察目标：Main = 聊天流；子 agent / 任务 = 观察视图
    match app.units.observe {
        // chat 需回写滚动状态（auto_scroll 到底恢复 / offset clamp），故传 &mut
        ObserveTarget::Main => chat::render_in_area(f, app, chat_area),
        _ => observe::render(f, chat_area, app),
    }
    if plan_h > 0 {
        plan::render(f, plan_area, app);
    }
    input::render(f, app, input_area);
    footer::render_footer(f, footer_area, app);

    // / 命令补全浮层（贴在输入框上方；输入可编辑且以 / 开头时显示——
    // 运行中也能用：回车执行的命令不该在看不见候选的情况下执行）
    if app.input_editable() && app.input.text.starts_with('/') {
        picker::render_commands(f, app, input_area);
    }

    // 浮层（会话选择 / 模型 / 帮助 / 配置）覆盖在最上层
    if app.picker.open {
        picker::render(f, app);
    }

    // 审批覆盖层：全屏卡片（覆盖在聊天区上方）
    if app.phase == AppPhase::WaitingPermission {
        approval::render_approval_modal(f, app, area);
    }

    // 提问覆盖层：ask_user 的逐题选择卡片
    if app.phase == AppPhase::WaitingQuestion {
        question::render_question_modal(f, app, area);
    }

    // 选区高亮与复制：跟随当前视图（主对话 / 观察的子 agent——各用自己
    // 的选区和滚动；任务视图是纯文本流，无选区）。审批 modal 显示时跳过
    if app.phase != AppPhase::WaitingPermission
        && let Some(view) = app.active_view()
    {
        selection::apply_highlight(
            f.buffer_mut(),
            &view.scroll.selection,
            view.scroll.offset,
            view.scroll.chat_area,
        );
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
    }
    // 当前视图同理（主视图已在上面消费过，不会重复）
    if let Some(v) = app.active_view_mut()
        && v.scroll.pending_copy
    {
        let w = v.scroll.chat_area.width as usize;
        let vis = full_visual_of(&mut v.chat, tick, w);
        v.scroll.copied_text = Some(selection::extract_text(&vis, &v.scroll.selection));
        v.scroll.pending_copy = false;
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
    use crate::app::ObserveTarget;
    use crate::test_support::{CursorRecorder, test_app};

    /// 空闲对话视图必须把光标交给终端——输入框有没有焦点，唯一的可见证据
    /// 就是它。用记录后端跑真实渲染管线：TestBackend 不记录光标指令，这一
    /// 条只有它能测
    #[tokio::test]
    async fn idle_chat_asks_terminal_for_cursor() {
        let mut app = test_app().await;
        let mut terminal = ratatui::Terminal::new(CursorRecorder::new(80, 30)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let backend = terminal.backend();
        assert!(backend.visible(), "空闲时终端光标应可见");
        let pos = backend.show.expect("空闲时应给出光标位置");
        // 布局：header 1 + chat + 输入框 3 + 单元条 1 + footer 1
        assert!(pos.y >= 24, "光标应落在输入框行，实际 {pos:?}");
        assert_eq!(
            pos.x, 1,
            "空输入时光标在内容起始列（行首缩进之后）: {pos:?}"
        );
    }

    /// 观察别的执行单元（任务视图）时输入框照旧可编辑，光标不能丢
    #[tokio::test]
    async fn observe_view_keeps_input_cursor() {
        let mut app = test_app().await;
        app.units.set_observe(ObserveTarget::Task("t1".into()));
        let mut terminal = ratatui::Terminal::new(CursorRecorder::new(80, 30)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        assert!(terminal.backend().visible(), "观察视图下输入框仍有焦点");
    }

    /// 审批挂起时输入框不可编辑：此时终端光标应隐藏（按键归审批卡）
    #[tokio::test]
    async fn approval_hides_input_cursor() {
        let mut app = test_app().await;
        app.phase = AppPhase::WaitingPermission;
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
        assert_eq!(pos.x, 1 + 4, "两个汉字各占 2 列，光标在其后: {pos:?}");
    }

    /// 超长单行**软换行**：内容折到下一视觉行，光标跟随（不再横向滚动）。
    /// 40 列终端 → 内容宽 38：50 个 ASCII 折成两行，光标落在第 2 视觉行第 12 列
    #[tokio::test]
    async fn long_line_soft_wraps_and_cursor_follows() {
        let mut app = test_app().await;
        app.input.text = "a".repeat(50);
        app.input.cursor = app.input.text.len();
        let mut terminal = ratatui::Terminal::new(CursorRecorder::new(40, 30)).unwrap();
        terminal.draw(|f| render(f, &mut app)).unwrap();
        let pos = terminal.backend().show.expect("应给出光标位置");
        // 输入框 4 行（2 视觉行 + 上下横线）贴在 footer/单元条上方 → 第 1 视觉行在
        // y=25、第 2 在 y=26；列 = 行首缩进 1 + 行内 12（50-38）
        assert_eq!(pos.y, 26, "光标应折到第 2 视觉行: {pos:?}");
        assert_eq!(pos.x, 1 + 12, "第 2 视觉行行内第 12 列: {pos:?}");
    }
}
