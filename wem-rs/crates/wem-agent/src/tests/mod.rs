//! 测试专用代码。只在 #[cfg(test)] 下编译，正式构建里没有这个模块。

mod support;
pub(crate) use support::*;
