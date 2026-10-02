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

use crate::app::{App, AppPhase, AppView};
use super::{approval, chat, docs, footer, header, input, picker, plan, question, selection};
use super::chat::full_visual;

/// Header 高度（1 行：猫图标 + 核心状态）
pub const HEADER_H: u16 = 1;

/// Footer 高度（1 行状态栏）
pub const FOOTER_H: u16 = 1;

pub fn render(f: &mut Frame, app: &mut App) {
    let area = f.area();

    // 输入区高度随输入行数自适应（+2 = 上下两条横线，max 终端的 1/4）
    let input_h = (app.input.line_count() as u16 + 2).min(area.height / 4).max(3);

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
    let input_area = Rect {
        x: area.x,
        y: footer_area.y.saturating_sub(input_h),
        width: area.width,
        height: input_h,
    };
    // 计划行：有活跃计划时在输入区上方占 1 行（chat 相应缩 1 行）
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

    // 文档视图：中间整块渲染文档浏览（无输入框，Tab/Esc 返回对话）
    if app.view == AppView::Docs {
        docs::render(f, app, chat_area);
        footer::render_footer(f, footer_area, app);
        return;
    }

    // chat 需回写滚动状态（auto_scroll 到底恢复 / offset clamp），故传 &mut
    chat::render_in_area(f, app, chat_area);
    if plan_h > 0 {
        plan::render(f, plan_area, app);
    }
    input::render(f, app, input_area);
    footer::render_footer(f, footer_area, app);

    // / 命令补全浮层（贴在输入框上方，仅 Idle 且 input 以 / 开头时显示）
    if app.phase == AppPhase::Idle && app.input.text.starts_with('/') {
        picker::render_commands(f, app, input_area);
    }

    // 会话选择浮层覆盖在最上层
    if app.phase == AppPhase::Picking {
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

    // 选区高亮（审批 modal 显示时跳过，避免高亮覆盖卡片）
    if app.phase != AppPhase::WaitingPermission {
        selection::apply_highlight(f.buffer_mut(), &app.scroll.selection, app.scroll.offset, app.scroll.chat_area);
    }
    // 待复制：从完整视觉行提取选区文本（低频操作，现场重建全量；跨窗口
    // 选中也能完整复制）
    if app.scroll.pending_copy {
        app.scroll.copied_text = Some(selection::extract_text(&full_visual(app), &app.scroll.selection));
        app.scroll.pending_copy = false;
    }
}
