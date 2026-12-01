//! 索引库的句柄：包着 wem-db 的 KnowledgeIndex 实现，把存储层的错误翻成 IndexError。
//! 表、SQL、行类型都在 wem-db；这里只认识契约。

use std::path::Path;
use std::sync::Arc;

use wem_db::{DbInitError, KnowledgeIndex, RepoError};

use wem_db::DocRows;
pub use wem_db::{Backlink, DocEntry, FileFacts, SearchHit};

// ─── 错误 ────────────────────────────────────────────────────────

/// 索引库操作失败。
#[derive(Debug, thiserror::Error)]
#[error("索引库操作失败: {0}")]
pub struct IndexError(#[source] RepoError);

impl From<RepoError> for IndexError {
    fn from(source: RepoError) -> Self {
        Self(source)
    }
}

// ─── 索引库 ──────────────────────────────────────────────────────

/// 一个工作空间的索引库。再开一份得到的是另一个句柄，读写各自在自己的连接上排队。
pub struct IndexStore(Arc<dyn KnowledgeIndex>);

impl IndexStore {
    /// 打开一个索引库文件。表不在这里就建，表结构的版本对不上就清空。
    /// 每个工作空间一份，放在它自己的 .wem 里。
    pub fn open_file(path: &Path) -> Result<Self, DbInitError> {
        Ok(Self(wem_db::open_knowledge_index(path)?))
    }

    // ─── 写 ──────────────────────────────────────────────────────

    /// 按篇替换索引行，同时记下它在哪个文件里。
    pub fn replace(&self, doc: &DocRows, path: &str, file: FileFacts) -> Result<(), IndexError> {
        self.0.replace_doc(doc, path, file)?;
        Ok(())
    }

    /// 文件换了路径，或者只是在原来的路径上重新存了一次，索引行不用变：
    /// 只更新路径、时间和大小。下一次扫描看到事实一致，就不会再打开它。
    pub fn relocate(&self, doc_id: &str, path: &str, file: FileFacts) -> Result<(), IndexError> {
        self.0.relocate_doc(doc_id, path, file)?;
        Ok(())
    }

    /// 一篇文档从工作空间里消失了，删掉它的全部行。
    pub fn remove(&self, doc_id: &str) -> Result<(), IndexError> {
        self.0.remove_doc(doc_id)?;
        Ok(())
    }

    /// 清空全部索引行。下一次扫描工作空间会把它重新算出来。
    pub fn clear(&self) -> Result<(), IndexError> {
        self.0.clear_docs()?;
        Ok(())
    }

    // ─── 读 ──────────────────────────────────────────────────────

    pub fn doc_by_path(&self, path: &str) -> Result<Option<DocEntry>, IndexError> {
        Ok(self.0.doc_by_path(path)?)
    }

    pub fn doc_of_block(&self, block_id: &str) -> Result<Option<String>, IndexError> {
        Ok(self.0.doc_of_block(block_id)?)
    }

    /// 按文档 ID 找它在哪个文件里。文件改名或移动之后，靠它认出这是原来那一篇。
    pub fn doc_by_id(&self, doc_id: &str) -> Result<Option<DocEntry>, IndexError> {
        Ok(self.0.doc_by_id(doc_id)?)
    }

    /// 工作空间里的全部文档，按路径排。
    pub fn docs(&self) -> Result<Vec<DocEntry>, IndexError> {
        Ok(self.0.docs()?)
    }

    /// 谁引用了某个目标，连引用方那一块的正文和所在文档的标题一起交回。
    pub fn refs_to(
        &self,
        target: &str,
        kind: wem_db::RefKind,
    ) -> Result<Vec<Backlink>, IndexError> {
        Ok(self.0.refs_to(target, kind)?)
    }

    /// 哪些块的正文里出现过某个词。doc 给了就只搜那一篇。
    pub fn search(
        &self,
        query: &str,
        doc: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SearchHit>, IndexError> {
        Ok(self.0.search(query, doc, limit)?)
    }
}
