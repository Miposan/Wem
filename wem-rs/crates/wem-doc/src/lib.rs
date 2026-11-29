//! wem-doc — 文档内核：一篇 wemd 文档的对象模型、读写与查询。
//!
//!
//! - document — 文档对象：块的树、块 ID 到位置的映射、文档属性、附件、认不出的部分
//! - block — 块与块的类型、属性，含认不出的类型和字段
//! - archive — zip 外壳：条目的读写
//! - manifest — 清单：格式版本和正文条目名
//! - body — 正文：块树的文本形式，读成块树、写成规范形式
//! - parse — 字节到文档
//! - write — 文档到字节，写文件时原子替换
//! - edit — 一次提交一组操作，原子生效，按提交撤销
//! - reserve — 子树占位

#![warn(unreachable_pub)]

mod archive;
mod block;
mod body;
mod document;
mod edit;
mod manifest;
mod parse;
mod reserve;
mod write;

#[cfg(test)]
mod tests;

pub use archive::{ArchiveError, Entry};
pub use block::{Block, BlockType, Blocks};
pub use body::BodyError;
pub use document::{Asset, AssetId, Document, Unrecognized};
pub use edit::{Applied, ApplyError, BlockVersion, InsertAt, Op, Stale};
pub use parse::ParseError;
pub use reserve::{Reservation, ReserveError};
pub use write::WriteError;
