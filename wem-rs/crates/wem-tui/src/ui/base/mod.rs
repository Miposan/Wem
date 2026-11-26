//! 基础原语：与具体画面无关的展示层工具
//!
//! - text：展示层文本工具（截断 / 计时 / token 格式化）
//! - layout：行级测量（逻辑行 wrap 成视觉行，虚拟滚动与滚动指示共用）
//! - theme：配色（6 套内置方案 + 全局当前方案）
//! - selection：鼠标选区高亮与文本提取（句柄挂在 app 的滚动状态上）

pub mod layout;
pub mod selection;
pub mod text;
pub mod theme;
