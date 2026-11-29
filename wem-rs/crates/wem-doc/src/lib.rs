//! wem-doc — 文档内核：一篇 wemd 文档的对象模型、读写与查询。
//!
//!
//! - document — 文档对象：块的树、块 ID 到位置的映射、文档属性、附件、认不出的部分
//! - block — 块与块的类型、属性，含认不出的类型和字段
//! - archive — zip 外壳：条目的读写
//! - manifest — 清单：格式版本和正文条目名
//! - parse — 字节到文档
//! - write — 文档到字节，写文件时原子替换
//! - edit — 改一块

#![warn(unreachable_pub)]

mod archive;
mod block;
mod document;
mod edit;
mod manifest;
mod parse;
mod write;

#[cfg(test)]
mod tests;

pub use archive::{ArchiveError, Entry};
pub use block::{Block, BlockType, Blocks};
pub use document::{Asset, AssetId, Document, Unrecognized};
pub use edit::EditError;
pub use parse::ParseError;
pub use write::WriteError;
