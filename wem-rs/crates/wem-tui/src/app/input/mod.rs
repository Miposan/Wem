//! 输入状态机
//!
//! - state：InputState（文本 / 光标 / 历史 / 命令补全）与显示宽度原语
//! - image_refs：提交前把 @图片路径 拆成附件引用

mod image_refs;
mod state;

pub use image_refs::split_image_refs;
pub use state::{
    INPUT_FRAME_ROWS, InputState, byte_at_display_width, char_end_at, char_start_before,
    display_col, visual_row_of, wrap_rows,
};
