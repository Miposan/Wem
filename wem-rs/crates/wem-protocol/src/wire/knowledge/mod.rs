//! 知识库的协议类型：块的类型、块树、改动的参数、接口上传的形状。
//!
//! 文件和接口用的是同一棵树，只有一处不同。文件里为了一条只写一个块，把属性平铺在
//! 块上；线上属性收在 props 里。收拢和摊开由读写文件的那一层负责。

mod block;
mod change;
mod document_change;
mod tree;
mod wire;

pub use block::BlockProps;
pub use change::{BlockChange, Position};
pub use document_change::DocumentChangeNotification;
pub use tree::{BlockNode, DocTree};
pub use wire::{
    AssetsPutParams, AssetsPutResult, Backlink, BlockLookup, BlockSearch, BlocksLookupParams,
    BlocksLookupResult, BlocksRefsParams, BlocksRefsResult, DocumentList, DocumentSnapshot,
    DocumentSummary, SearchHit, WorkspaceInfo, WorkspacesCloseParams, WorkspacesListResult,
    WorkspacesOpenParams, WorkspacesOpenResult,
};
