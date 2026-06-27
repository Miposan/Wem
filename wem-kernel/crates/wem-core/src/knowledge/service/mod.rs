//! 领域服务层 — document / block 的领域逻辑（调 storage trait）。

pub mod block;
pub mod document;

pub use block::BlockService;
pub use document::DocumentService;
