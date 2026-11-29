//! 测试专用代码。只在 #[cfg(test)] 下编译，正式构建里没有这个模块。

mod frame_probe;
mod memory_daemon;
mod support;
mod wire_view;

pub(crate) use memory_daemon::MemoryDaemon;
pub(crate) use support::*;
