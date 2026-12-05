//! layer — 工具层的接口与登记（工具层内部，对外统一从 crate::agent::tools 取）。
//!
//! 写工具的人只读这个目录：声明面（interface）、参数解析（args）、调用环境与结果
//! （context / result）、模型可见规格（spec）、登记表（registry）、可见性
//! （tool_surface）、编辑守卫（edit_guard）、读过的指纹（file_tracker）、
//! 编辑快照与工具产物的存储出口（edit_snapshot / artifact，实现在 wem-agent）、
//! 组装出口的结果配对（pairing）、
//! 外部来源的挂载面（来源 id 与披露在 registry / spec）。工具测试共用的夹具
//! 在 crate 根的 tests 子树（crate::tests）。

pub mod args;
pub(crate) mod artifact;
pub mod context;
pub mod edit_guard;
pub(crate) mod edit_snapshot;
pub mod file_tracker;
pub mod interface;
pub(crate) mod pairing;
pub mod registry;
pub mod result;
pub(crate) mod spec;
pub(crate) mod tool_surface;
