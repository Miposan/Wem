//! UI 渲染层
//!
//! 模块组织：
//! - screen — 整屏布局与渲染顺序（ui::render 唯一入口）
//! - header / chat / input / footer — 四个固定区块
//! - units — 执行单元条（输入框下方、页脚上方一行；观察切换入口）
//! - observe — 观察视图（子 agent 文本流 / 任务输出）
//! - queue — 排队区（输入框上方一块；运行中入队的消息逐条显示）
//! - docs — 文档视图（Tab 切换的中间整块）
//! - approval — 权限审批全屏卡片
//! - bands — 底部区块栈（自报高度，从底边往上堆叠）
//! - question — 提问浮层（ask_user 的逐题选择卡片）
//! - picker — 会话选择 / 命令补全浮层
//! - selection — 鼠标选区高亮与文本提取
//! - streaming — 流式正文的增量渲染（稳定前缀缓存 + 未闭合围栏增量高亮）
//! - layout — 行级测量（逻辑行 wrap 成视觉行，虚拟滚动数据源）
//! - markdown — markdown 渲染（pulldown-cmark + syntect）
//! - config_form — 模型配置表单（/config；状态在 app/config_form.rs）
//! - hints — 键位提示的单一来源（footer 与浮层底行共用）
//! - text — 展示层文本工具（截断 / 计时 / token 格式化）
//! - theme — 配色

pub mod approval;
pub mod bands;
pub mod chat;
pub mod config_form;
pub mod docs;
pub mod footer;
pub mod header;
pub mod hints;
pub mod input;
pub mod layout;
pub mod markdown;
pub mod observe;
pub mod picker;
pub mod queue;
pub mod question;
pub mod screen;
pub mod selection;
pub mod streaming;
pub mod text;
pub mod theme;
pub mod units;

pub use screen::render;
