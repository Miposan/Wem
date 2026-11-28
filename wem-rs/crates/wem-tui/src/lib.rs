//! wem-tui — 终端 UI 客户端库
//!
//! TUI 渲染 + 交互 + WS 客户端，只依赖 wem-protocol（客户端契约：报文形状与
//! 配置文件形状都在里面）与机器环境的约定（wem-layout）。
//! 装成可执行文件（wem 的主模式）是入口包 crates/wem 的事——库自己不
//! 引用内核或服务端，测试替身（memory_daemon）才在 cfg(test) 下拉 wem-agent。
//!
//! 模块组织：
//! - run — ratatui 事件主循环（crossterm 事件 → App 状态 → 绘制）
//! - app — App 状态机（子 struct + 分文件 impl）
//! - ui — 渲染管线：绘制 + 渲染缓存类型（markdown 解析结果、流式增量
//!   高亮器、选区状态）。这些类型住在 ui 而句柄挂在 app 状态上（跨帧复用，
//!   没有它们每帧都要重解析、重高亮）；ui 每帧回写少量布局事实（输入区矩形、
//!   光标落点、滚动 offset）给 app。这两条都是明说的约定，不是分层的漏洞——
//!   依赖方向是 app ⇄ ui 的类型级互引，改动这两处要一起看
//! - daemon_api / ws_client — daemon 连接抽象 + WS 实现
//! - commands / ide_context — 输入辅助与上下文

#![warn(unreachable_pub)]

pub mod app;
pub mod commands;
pub mod daemon_api;
pub mod ide_context;
#[cfg(test)]
pub mod memory_daemon;
pub mod run;
pub mod terminal;
#[cfg(test)]
pub(crate) mod test_support;
pub mod ui;
pub mod ws_client;

pub use run::run;

/// 读主题偏好（tui-state.json 的 theme 字段；无文件 = 空 = 默认）。
/// main 在 App 构造前需要它（App 还没建，load_tui_state 是 pub(crate)）
pub fn load_theme_preference() -> String {
    app::session::ops::load_tui_state().theme
}
