//! 块树：一篇文档的正文——文档、块、块的属性、块的类型。
//!
//! 知识库自己的领域模型。读文件、建索引、改树、存盘都建在它上面。线上的同形类型在
//! wem-protocol，两份各自独立，换算只在 daemon 的接口层。
//!
//! - doc_tree — 一篇文档：根、标题、子块
//! - block_node — 树里的一个块
//! - block_props — 块的属性，类型相关
//! - block_type — 块的类型词汇表：有哪些类型，各属于哪一族

mod block_node;
mod block_props;
mod block_type;
mod doc_tree;

pub use block_node::BlockNode;
pub use block_props::BlockProps;
pub use block_type::BlockType;
pub use doc_tree::DocTree;
