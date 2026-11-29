//! Knowledge — 知识库
//!
//! Wem 的知识库。事实是一篇文档一个包，放在工作空间的文件夹里；索引是从包算出来的。
//!
//! - wemd — 文档包：一篇文档的文件表示（格式的读写在 wem-doc），资源的内容哈希，块和文档的 ID
//! - index — 索引：从包算出来的行，存进 SQLite，可以随时重建
//! - workspace — 工作空间：一个文件夹加它的 .wem。打开、扫描、改文档都从这里走；
//!   它的 naming 管文档的文件名和文件夹规则
//! - editing — 改一棵块树：在树上做的四个操作（ops），和每种块类型的规则（rules）
//!
//! 块树（tree）是知识库自己的领域模型：文档、块、块的属性、块的类型。文件里的那份同形
//! 结构在 wem-doc，管原样存取；线上的同形类型在 wem-protocol。三份各自独立，换算分别在
//! wemd 和 daemon 的接口层。
//! 使用方只有 daemon：接口处理调工作空间。给 agent 用的文档工具还没有做。

#![warn(unreachable_pub)]

pub mod editing;
pub mod index;
pub mod tree;
pub mod wemd;
pub mod workspace;
