//! UI 渲染层
//!
//! 布局职责划分（对标 Claude Code / CodeWhale）：
//!   顶部 1 行 → Header：你在哪 — wem + model + context% + git
//!   中间     → Chat：对话条目 + 流式文本 + 选区
//!   底部 N 行 → Input：多行输入框 + 光标 + 权限模式提示符 + placeholder
//!   底部 1 行 → Footer：你在干嘛 — mode chip + status + tokens + key hints
//!
//! 配色统一走 theme（mode_color/mode_label 是权限模式色的单一来源）。

pub mod markdown;
pub mod chat;
pub mod docs;
pub mod input;
pub mod footer;
pub mod header;
pub mod approval;
pub mod picker;
pub mod layout;
pub mod theme;
pub mod selection;

use ratatui::{Frame, layout::Rect};
use super::app::{App, AppPhase, AppView};

/// Header 高度（1 行：猫图标 + 核心状态）
pub const HEADER_H: u16 = 1;

/// Footer 高度（1 行状态栏）
pub const FOOTER_H: u16 = 1;

pub fn render(f: &mut Frame, app: &mut App) {
    let area = f.area();

    // 输入区高度随输入行数自适应（min 2 = 1行文本+提示符，max 终端的 1/4）
    let input_lines = app.input.split('\n').count().max(1) as u16;
    let input_h = (input_lines + 1).min(area.height / 4).max(2);

    // 审批状态下输入区仅需 2 行（消息+快捷键）
    let input_h = if app.phase == AppPhase::WaitingPermission {
        2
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
    let chat_area = Rect {
        x: area.x,
        y: area.y + HEADER_H,
        width: area.width,
        height: input_area.y.saturating_sub(area.y + HEADER_H),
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
    input::render(f, app, input_area);
    footer::render_footer(f, footer_area, app);

    // `/` 命令补全浮层（贴在输入框上方，仅 Idle 且 input 以 / 开头时显示）
    if app.phase == AppPhase::Idle && app.input.starts_with('/') {
        picker::render_commands(f, app, input_area);
    }

    // 会话选择浮层覆盖在最上层
    if app.phase == AppPhase::PickingSession {
        picker::render(f, app);
    }

    // 审批覆盖层：全屏卡片（覆盖在聊天区上方）
    if app.phase == AppPhase::WaitingPermission {
        approval::render_approval_modal(f, app, area);
    }

    // 选区高亮（审批 modal 显示时跳过，避免高亮覆盖卡片）
    if app.phase != AppPhase::WaitingPermission {
        selection::apply_highlight(f.buffer_mut(), &app.selection, app.scroll_offset, app.chat_area);
    }
    // 待复制：提取选区文本（mouse-up 时选区全在窗口）
    if app.pending_copy {
        app.copied_text = Some(selection::extract_text(
            f.buffer_mut(),
            &app.selection,
            app.scroll_offset,
            app.chat_area,
        ));
        app.pending_copy = false;
    }
}
