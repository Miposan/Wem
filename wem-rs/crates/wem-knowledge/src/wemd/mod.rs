//! 文档包：一篇文档一个文件。
//!
//! 文件是标准 zip，扩展名 .wemd。格式本身（manifest.json 清单、清单指定的正文条目、assets/
//! 下的资源、认不出的东西）由 wem-doc 原样存取：读进来是什么，写回去还是什么。这一层换成
//! 知识库的块树，并管资源的内容哈希——文件是事实，索引、链接、检索都从这里算出来。
//!
//! - package：一篇文档的文件表示，和块树之间的换算；打开和保存
//! - body：正文，两种块树表示的换算和一棵树的合法性
//! - assets：资源，按内容哈希命名，扩展名和 MIME 的对照
//! - id：文档和块的 ID
//!
//! 块树本身（DocTree、BlockNode）在 crate::tree 里，文件里的那份同形结构在 wem-doc。

mod assets;
mod body;
mod id;
mod package;

pub use assets::{Asset, AssetId};
pub use body::{BodyError, canonical, parse, validate};
pub use id::new_id;
pub use package::{EXTENSION, Package, PackageError};
