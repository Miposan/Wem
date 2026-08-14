//! 领域模型层 — document / block 实体（领域主体，不依赖 Loro）
//!
//! 这是 knowledge 的「领域主体」。`Document` 和 `Block` 是产品 / API / 前端 /
//! agent 操作的对象；LoroTree 只是它们的存储/同步实现（封装在 [`crate::knowledge::storage`] 内部）。
//!
//! 领域层规则：
//! - 这里的类型**不依赖 Loro**（纯领域 struct + serde）
//! - storage 层负责 Loro ↔ 领域 的相互组装
//! - service / handler / agent 只认这里的类型，不碰 Loro API

pub mod block;
pub mod block_type;
pub mod document;

pub use block::{Block, BlockProperties, BlockTreeIndex, MoveTarget};
pub use block_type::BlockType;
pub use document::Document;
