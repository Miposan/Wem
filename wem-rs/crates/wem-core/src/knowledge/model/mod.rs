//! re-export 知识库协议模型（定义在 wem-protocol）
//!
//! Document / Block / BlockType 是客户端↔服务端共享的领域实体，
//! 统一放 wem-protocol。内核通过 `crate::knowledge::model::{...}` 使用。

pub use wem_protocol::knowledge::{
    Block, BlockProperties, BlockTreeIndex, BlockType, Document, MoveTarget,
};
