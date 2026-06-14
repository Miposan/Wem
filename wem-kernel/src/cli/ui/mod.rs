//! UI 渲染层
//!
//! 顶部：宠物栏（猫 + 仪表盘）
//! 中间：聊天区
//! 底部：输入区

pub mod markdown;
pub mod chat;
pub mod input;
pub mod pet;
pub mod picker;
pub mod layout;
pub mod theme;
pub mod selection;

use ratatui::{Frame, layout::Rect};
use super::app::{App, AppPhase};

pub fn render(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let pet_h = pet::bar_height();

    // 输入区高度随输入行数自适应（min 3 = 边框+2行，max 终端的 1/3），
    // 避免多行输入时内容溢出、光标跑出区域。
    let input_lines = app.input.split('\n').count().max(1) as u16;
    let input_h = (input_lines + 1).min(area.height / 3).max(3);

    let pet_area = Rect {
        x: area.x,
        y: area.y,
        width: area.width,
        height: pet_h,
    };
    let input_area = Rect {
        x: area.x,
        y: area.y + area.height.saturating_sub(input_h),
        width: area.width,
        height: input_h,
    };
    let chat_area = Rect {
        x: area.x,
        y: area.y + pet_h,
        width: area.width,
        height: area.height.saturating_sub(pet_h + input_h),
    };

    pet::render(f, pet_area, app);
    // chat 需回写滚动状态（auto_scroll 到底恢复 / offset clamp），故传 &mut
    chat::render_in_area(f, app, chat_area);
    input::render(f, app, input_area);

    // `/` 命令补全浮层（贴在输入框上方，仅 Idle 且 input 以 / 开头时显示）
    if app.phase == AppPhase::Idle && app.input.starts_with('/') {
        picker::render_commands(f, app, input_area);
    }

    // 会话选择浮层覆盖在最上层
    if app.phase == AppPhase::PickingSession {
        picker::render(f, app);
    }

    // 选区高亮：选区绝对视觉行映射到当前窗口内的 buffer cell 反色
    selection::apply_highlight(f.buffer_mut(), &app.selection, app.scroll_offset, app.chat_area);
    // 待复制：提取选区文本（mouse-up 时选区全在窗口），OSC 52 由 cli 在 draw 后发出
    if app.pending_copy {
        app.copied_text = Some(selection::extract_text(f.buffer_mut(), &app.selection, app.scroll_offset, app.chat_area));
        app.pending_copy = false;
    }
}
