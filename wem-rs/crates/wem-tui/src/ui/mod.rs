//! UI 渲染层（纯函数：状态 → Buffer；不持可变状态、不做 async）
//!
//! 按画面面分目录，一个目录一个面：
//! - base — 基础原语：文本截断 / 行级测量 / 配色 / 鼠标选区
//! - chat — 对话区：条目、流式正文、工具卡，以及观察视图（子 agent / 任务）
//! - markdown — markdown 渲染（pulldown-cmark + syntect）
//! - overlay — 整块浮起的面：审批卡、提问面板、picker、/config 表单、/context 页
//! - shell — 外壳与固定控件：整屏布局（ui::render 唯一入口）、顶部状态栏、
//!   输入框、执行单元条、排队区、键位提示、底部区块栈
//!
//! frame_probe 是手动基准（跨两面：处理一个字符 + 画一帧），只在 cfg(test) 下编译。
//!
//! 各子目录的模块同时按搬家前的路径转出，`crate::ui::X` 的既有引用不必改。

pub mod base;
pub mod chat;
pub mod markdown;
pub mod overlay;
pub mod shell;

// ─── 搬家前的模块路径（crate::ui::<mod>）转出 ──────────────────

pub use base::{layout, selection, text, theme};
pub use chat::{observe, streaming};
pub use overlay::{approval, config_form, context_view, picker, question};
pub use shell::{bands, header, hints, input, queue, screen, units};

pub use screen::render;

#[cfg(test)]
mod frame_probe;
