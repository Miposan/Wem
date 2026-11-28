//! 每个接口方法一个用例入口：按句柄找到工作空间，做这件事，把该发的变更发出去。

use std::sync::Arc;

use wem_knowledge::editing::{self, OpError};
use wem_knowledge::index::DocEntry;
use wem_knowledge::index::rows::RefKind;
use wem_protocol::wire::knowledge::{
    AssetsPutResult, Backlink, BlockChange, BlockLookup, BlockNode, DocTree, DocumentSnapshot,
    DocumentSummary, Position, SearchHit,
};

use super::UseCaseError;
use super::events::KnowledgeEvent;
use super::workspaces::{Knowledge, OpenWorkspace};

/// 全文搜索默认返回的条数上限
const DEFAULT_SEARCH_LIMIT: usize = 50;

impl Knowledge {
    /// 按句柄要一个打开着的工作空间。句柄对不上是这个工作空间没有打开，
    /// 比如它已经被关掉。
    fn require(&self, handle: &str) -> Result<Arc<OpenWorkspace>, UseCaseError> {
        self.opened(handle)
            .ok_or_else(|| UseCaseError::NotFound(format!("没有打开句柄是 {handle} 的工作空间")))
    }

    // ─── 文档 ───

    /// 工作空间里有哪些文档。只碰索引，不等改文档的锁。
    pub(crate) fn list_documents(
        &self,
        handle: &str,
    ) -> Result<Vec<DocumentSummary>, UseCaseError> {
        let entries = self.require(handle)?.read().index().docs()?;
        Ok(entries.into_iter().map(summary).collect())
    }

    /// 打开一篇文档：整棵树和它此刻的版本号。
    pub(crate) fn document(
        &self,
        handle: &str,
        doc_id: &str,
    ) -> Result<DocumentSnapshot, UseCaseError> {
        Ok(self
            .require(handle)?
            .edit(|workspace| workspace.open_document(doc_id))?)
    }

    /// 新建一篇文档，告诉大家它出现了。
    pub(crate) fn create_document(
        &self,
        handle: &str,
        folder: &str,
        title: &str,
    ) -> Result<DocumentSnapshot, UseCaseError> {
        let created = self
            .require(handle)?
            .edit(|workspace| workspace.create(folder, title))?;
        self.announce(KnowledgeEvent::Changed {
            workspace: handle.to_string(),
            doc_id: created.document.id.clone(),
        });
        Ok(created)
    }

    /// 改一篇文档的标题。文件名跟着标题走，文档的 ID 不变。
    pub(crate) fn rename_document(
        &self,
        handle: &str,
        doc_id: &str,
        version: Option<&str>,
        title: &str,
    ) -> Result<DocumentSnapshot, UseCaseError> {
        let opened = self
            .require(handle)?
            .edit(|workspace| workspace.rename(doc_id, version, title))?;
        self.announce(KnowledgeEvent::Changed {
            workspace: handle.to_string(),
            doc_id: doc_id.to_string(),
        });
        Ok(opened)
    }

    /// 把一篇文档挪到另一个文件夹。
    pub(crate) fn move_document(
        &self,
        handle: &str,
        doc_id: &str,
        version: Option<&str>,
        folder: &str,
    ) -> Result<DocumentSnapshot, UseCaseError> {
        let opened = self
            .require(handle)?
            .edit(|workspace| workspace.move_to(doc_id, version, folder))?;
        self.announce(KnowledgeEvent::Changed {
            workspace: handle.to_string(),
            doc_id: doc_id.to_string(),
        });
        Ok(opened)
    }

    /// 删掉一篇文档，告诉大家它没了。
    pub(crate) fn delete_document(
        &self,
        handle: &str,
        doc_id: &str,
        version: Option<&str>,
    ) -> Result<(), UseCaseError> {
        self.require(handle)?
            .edit(|workspace| workspace.delete(doc_id, version))?;
        self.announce(KnowledgeEvent::Deleted {
            workspace: handle.to_string(),
            doc_id: doc_id.to_string(),
        });
        Ok(())
    }

    // ─── 块操作 ───

    /// 在一篇文档里插一个块。
    pub(crate) fn insert_block(
        &self,
        handle: &str,
        doc_id: &str,
        version: Option<&str>,
        at: Position,
        block: BlockNode,
    ) -> Result<DocumentSnapshot, UseCaseError> {
        self.edit_block(handle, doc_id, version, |tree| {
            editing::insert(tree, at, block)
        })
    }

    /// 改一个块的内容或属性。
    pub(crate) fn update_block(
        &self,
        handle: &str,
        doc_id: &str,
        version: Option<&str>,
        block_id: &str,
        change: BlockChange,
    ) -> Result<DocumentSnapshot, UseCaseError> {
        self.edit_block(handle, doc_id, version, |tree| {
            editing::update(tree, block_id, change)
        })
    }

    /// 把一个块挪到另一个位置。
    pub(crate) fn move_block(
        &self,
        handle: &str,
        doc_id: &str,
        version: Option<&str>,
        block_id: &str,
        to: Position,
    ) -> Result<DocumentSnapshot, UseCaseError> {
        self.edit_block(handle, doc_id, version, |tree| {
            editing::move_node(tree, block_id, to)
        })
    }

    /// 删掉一个块。
    pub(crate) fn delete_block(
        &self,
        handle: &str,
        doc_id: &str,
        version: Option<&str>,
        block_id: &str,
    ) -> Result<DocumentSnapshot, UseCaseError> {
        self.edit_block(handle, doc_id, version, |tree| {
            editing::delete(tree, block_id)
        })
    }

    /// 在一篇文档上做一个块操作，交回改完的树，再告诉大家它变了。
    fn edit_block(
        &self,
        handle: &str,
        doc_id: &str,
        version: Option<&str>,
        operation: impl FnOnce(&mut DocTree) -> Result<(), OpError>,
    ) -> Result<DocumentSnapshot, UseCaseError> {
        let opened = self
            .require(handle)?
            .edit(|workspace| workspace.edit(doc_id, version, operation))?;
        self.announce(KnowledgeEvent::Changed {
            workspace: handle.to_string(),
            doc_id: doc_id.to_string(),
        });
        Ok(opened)
    }

    // ─── 只读查询 ───

    /// 搜正文。只碰索引，不等改文档的锁。
    pub(crate) fn search_blocks(
        &self,
        handle: &str,
        query: &str,
        doc_id: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Vec<SearchHit>, UseCaseError> {
        let limit = limit.unwrap_or(DEFAULT_SEARCH_LIMIT);
        Ok(self
            .require(handle)?
            .read()
            .index()
            .search(query, doc_id, limit)?)
    }

    /// 谁引用了这个块。只碰索引。
    pub(crate) fn refs_to_block(
        &self,
        handle: &str,
        block_id: &str,
    ) -> Result<Vec<Backlink>, UseCaseError> {
        Ok(self
            .require(handle)?
            .read()
            .index()
            .refs_to(block_id, RefKind::Block)?)
    }

    /// 谁引用了这篇文档：指向它本身的，和指向它任意一个块的。
    pub(crate) fn refs_to_doc(
        &self,
        handle: &str,
        doc_id: &str,
    ) -> Result<Vec<Backlink>, UseCaseError> {
        Ok(self
            .require(handle)?
            .read()
            .index()
            .refs_to(doc_id, RefKind::Doc)?)
    }

    /// 按块 ID 取块本身，连子块一起。只碰索引和读文件。
    pub(crate) fn lookup_blocks(
        &self,
        handle: &str,
        block_ids: &[String],
    ) -> Result<Vec<BlockLookup>, UseCaseError> {
        Ok(self.require(handle)?.read().lookup(block_ids)?)
    }

    // ─── 资源 ───

    /// 把一份资源放进文档的包里，交回资源 ID 和这一版文档。
    pub(crate) fn put_asset(
        &self,
        handle: &str,
        doc_id: &str,
        version: Option<&str>,
        bytes: Vec<u8>,
        mime: Option<&str>,
    ) -> Result<AssetsPutResult, UseCaseError> {
        let put = self
            .require(handle)?
            .edit(|workspace| workspace.put_asset(doc_id, version, bytes, mime))?;
        self.announce(KnowledgeEvent::Changed {
            workspace: handle.to_string(),
            doc_id: doc_id.to_string(),
        });
        Ok(put)
    }

    /// 取一份资源的字节和它的类型。只读，不占改文档的锁。
    pub(crate) fn asset(
        &self,
        handle: &str,
        doc_id: &str,
        asset_id: &str,
    ) -> Result<(String, Vec<u8>), UseCaseError> {
        let asset = self.require(handle)?.read().asset(doc_id, asset_id)?;
        Ok((asset.mime().to_string(), asset.bytes))
    }
}

/// 索引里的一行，变成列表里的一篇。文件夹是路径去掉文件名那一段。
fn summary(doc: DocEntry) -> DocumentSummary {
    let folder = doc
        .path
        .rsplit_once('/')
        .map(|(folder, _)| folder)
        .unwrap_or_default();
    DocumentSummary {
        doc_id: doc.doc_id,
        title: doc.title,
        folder: folder.to_string(),
    }
}
