//! 索引：从一个工作空间的文档包算出来的查询结构。
//!
//! 索引只回答「查得快」。文档包是事实，这里的每一行都能从包里重新算出来：
//! 删掉索引库重建之后，结果和重建前一致。
//!
//! - rows：从一个包算出索引行。纯函数，不碰数据库
//! - schema：索引库的表
//! - store：把行存进 SQLite，按篇替换，回答查询

pub mod rows;
mod schema;
mod store;

pub use rows::{BlockRow, DocRows, RefKind, RefRow, SearchRow};
pub use store::{DocEntry, FileFacts, IndexError, IndexStore};
pub use wem_protocol::knowledge::{Backlink, SearchHit};
