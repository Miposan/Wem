//! wem-tui — 终端 UI 客户端（lib + bin）
//!
//! 库：TUI 渲染 + 交互 + WS 客户端，只依赖 wem-protocol（客户端契约）。
//! 二进制入口 wem 在 main.rs（客户端，通过 WS 连 daemon）。
//!
//! 模块组织：
//! - run — ratatui 事件主循环（crossterm 事件 → App 状态 → 绘制）
//! - app — App 状态机（子 struct + 分文件 impl）
//! - ui — 渲染层（纯绘制，不改状态）
//! - daemon_api / ws_client — daemon 连接抽象 + WS 实现
//! - commands / ide_context / markdown_blocks — 输入辅助与上下文

#![warn(unreachable_pub)]

pub mod app;
pub mod commands;
pub mod daemon_api;
pub mod ide_context;
pub mod markdown_blocks;
#[cfg(test)]
pub mod memory_daemon;
pub mod run;
#[cfg(test)]
pub(crate) mod test_support;
pub mod ui;
pub mod ws_client;

/// 读主题偏好（tui-state.json 的 theme 字段；无文件 = 空 = 默认）。
/// main 在 App 构造前需要它（App 还没建，load_tui_state 是 pub(crate)）
pub fn load_theme_preference() -> String {
    app::session_ops::load_tui_state().theme
}

pub use run::run;
