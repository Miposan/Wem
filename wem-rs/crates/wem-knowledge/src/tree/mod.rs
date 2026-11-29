//! 块树：一篇文档的正文——文档、块、块的属性、块的类型。
//!
//! 知识库自己的领域模型，管语义：类型属于哪一族、能不能装子块、改完合不合规矩、怎么进索引。
//! 文件里的那份同形结构在 wem-doc（Document、Block），只管原样存取——认不出的类型和字段
//! 一律留着，不判断含义。两份的换算在 crate::wemd。
//!
//! 线上的同形类型在 wem-protocol，两份各自独立，换算只在 daemon 的接口层。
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
