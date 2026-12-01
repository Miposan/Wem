//! 索引：从一个工作空间的文档包算出来的查询结构。
//!
//! 索引只回答「查得快」。文档包是事实，这里的每一行都能从包里重新算出来；
//! 删掉索引库重建之后，结果和重建前一致。
//!
//! - rows：从一个包算出索引行。纯函数，不碰数据库
//! - store：索引库句柄，包着 wem-db 的 KnowledgeIndex 契约；表与 SQL 都在那边

pub mod rows;
mod store;

pub use store::{Backlink, DocEntry, FileFacts, IndexError, IndexStore, SearchHit};
pub use wem_db::{DocRows, RefKind};
