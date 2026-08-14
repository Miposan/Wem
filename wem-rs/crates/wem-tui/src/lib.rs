//! wem-tui — 终端 UI 客户端（lib + bin）
//!
//! 库：TUI 渲染 + 交互 + WS 客户端，不依赖 wem-daemon。
//! 二进制入口 `wem` 在 main.rs（客户端，通过 WS 连 daemon）。

pub mod tui;
