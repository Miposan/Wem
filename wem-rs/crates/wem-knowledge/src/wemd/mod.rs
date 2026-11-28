//! 文档包：一篇文档一个文件。
//!
//! 文件是标准 zip，扩展名 .wemd。里面三样东西各在固定的位置：manifest.json 是清单，
//! 正文条目的名字由清单指定，资源都在 assets/ 下。文件是事实，索引、链接、检索
//! 都从包里算出来。读写都走这里，保证解析再保存逐字节不变。
//!
//! - manifest：清单，包格式的版本和正文条目的名字
//! - body：正文，JSON 块树的解析、校验和规范打印
//! - block_type：块的类型词汇表（线上的 block_type 是名字字符串）
//! - assets：资源，按内容哈希命名
//! - archive：zip 外壳，条目的读写
//! - package：包本身，打开和保存
//! - id：文档和块的 ID

mod archive;
mod assets;
mod block_type;
mod body;
mod id;
mod manifest;
mod package;

pub use archive::{ArchiveError, Entry};
pub use assets::{Asset, AssetId};
pub use block_type::BlockType;
pub use body::{BodyError, canonical, parse, validate};
pub use id::new_id;
pub use manifest::{FORMAT, MANIFEST_ENTRY, TEXT_ENTRY};
pub use package::{EXTENSION, Package, PackageError};
pub use wem_protocol::wire::knowledge::{BlockNode, DocTree};
