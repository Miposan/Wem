//! UI 渲染层
//!
//! 模块组织：
//! - screen — 整屏布局与渲染顺序（ui::render 唯一入口）
//! - header / chat / input / footer — 四个固定区块
//! - plan — 计划进度行（输入框上方一行；update_plan 的渲染）
//! - docs — 文档视图（Tab 切换的中间整块）
//! - approval — 权限审批全屏卡片
//! - question — 提问浮层（ask_user 的逐题选择卡片）
//! - picker — 会话选择 / 命令补全浮层
//! - selection — 鼠标选区高亮与文本提取
//! - layout — 行级测量（逻辑行 wrap 成视觉行，虚拟滚动数据源）
//! - markdown — markdown 渲染（pulldown-cmark + syntect）
//! - theme — 配色

pub mod approval;
pub mod chat;
pub mod docs;
pub mod footer;
pub mod header;
pub mod input;
pub mod layout;
pub mod markdown;
pub mod picker;
pub mod plan;
pub mod question;
pub mod config_form;
pub mod screen;
pub mod selection;
pub mod text;
pub mod theme;

pub use screen::render;
