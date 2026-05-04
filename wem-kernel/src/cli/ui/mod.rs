//! UI 渲染层
//!
//! 顶部：宠物栏（猫 + 仪表盘）
//! 中间：聊天区
//! 底部：输入区

pub mod markdown;
pub mod chat;
pub mod input;
pub mod pet;

use ratatui::{Frame, layout::Rect};
use super::app::App;

pub fn render(f: &mut Frame, app: &App) {
    let area = f.area();
    let pet_h = pet::bar_height();

    let pet_area = Rect {
        x: area.x,
        y: area.y,
        width: area.width,
        height: pet_h,
    };
    let input_area = Rect {
        x: area.x,
        y: area.y + area.height.saturating_sub(3),
        width: area.width,
        height: 3,
    };
    let chat_area = Rect {
        x: area.x,
        y: area.y + pet_h,
        width: area.width,
        height: area.height.saturating_sub(pet_h + 3),
    };

    pet::render(f, pet_area, app);
    chat::render_in_area(f, app, chat_area);
    input::render(f, app, input_area);
}
