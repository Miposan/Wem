//! Document 领域服务
//!
//! 封装 document 的领域逻辑（生成 doc_id / 时间戳，调 [`DocumentStore`]）。
//! 是 handler / agent 调用的入口。

use std::collections::HashSet;
use std::sync::Arc;

use chrono::Utc;
use uuid::Uuid;

use crate::knowledge::model::Document;
use crate::knowledge::storage::{DocumentStore, StoreError};

/// Document 领域服务
pub struct DocumentService {
    store: Arc<dyn DocumentStore>,
}

impl DocumentService {
    pub fn new(store: Arc<dyn DocumentStore>) -> Self {
        Self { store }
    }

    /// 创建 document（自动生成 doc_id / 时间戳）
    pub fn create(
        &self,
        title: &str,
        parent_doc_id: Option<&str>,
        icon: Option<&str>,
        author: &str,
    ) -> Result<Document, StoreError> {
        let now = Utc::now().to_rfc3339();
        let doc = Document {
            doc_id: Uuid::new_v4().to_string(),
            title: title.to_string(),
            icon: icon.map(String::from),
            file_ids: Vec::new(),
            tags: Vec::new(),
            parent_doc_id: parent_doc_id.map(String::from),
            created: now.clone(),
            modified: now,
            author: author.to_string(),
        };
        self.store.create_document(&doc)?;
        Ok(doc)
    }

    pub fn get(&self, doc_id: &str) -> Result<Option<Document>, StoreError> {
        self.store.get_document(doc_id)
    }

    pub fn list_children(&self, parent_doc_id: Option<&str>) -> Result<Vec<Document>, StoreError> {
        self.store.list_children(parent_doc_id)
    }

    pub fn rename(&self, doc_id: &str, title: &str) -> Result<(), StoreError> {
        self.store.rename_document(doc_id, title)
    }

    pub fn move_to(&self, doc_id: &str, new_parent: Option<&str>) -> Result<(), StoreError> {
        self.store.move_document(doc_id, new_parent)
    }

    pub fn delete(&self, doc_id: &str) -> Result<(), StoreError> {
        self.store.delete_document(doc_id)
    }

    pub fn mount_file(&self, doc_id: &str, file_id: &str) -> Result<(), StoreError> {
        self.store.mount_file(doc_id, file_id)
    }

    pub fn unmount_file(&self, doc_id: &str, file_id: &str) -> Result<(), StoreError> {
        self.store.unmount_file(doc_id, file_id)
    }

    /// 面包屑：从当前文档沿 parent 链向上到根（根在前，当前在末尾）。
    ///
    /// 纯读操作；用 HashSet 防御 parent 链成环（理论上 CRDT 不该出现，但兜底）。
    pub fn breadcrumb(&self, doc_id: &str) -> Result<Vec<Document>, StoreError> {
        let mut chain = Vec::new();
        let mut visited: HashSet<String> = HashSet::new();
        let mut cur_id: Option<String> = Some(doc_id.to_string());
        while let Some(id) = cur_id {
            if !visited.insert(id.clone()) {
                break; // 环防御：已访问过的 doc_id，中断
            }
            let doc = match self.store.get_document(&id)? {
                Some(d) => d,
                None => break, // parent 指向不存在的文档，中断
            };
            cur_id = doc.parent_doc_id.clone();
            chain.push(doc);
        }
        chain.reverse();
        Ok(chain)
    }
}

// agent 与笔记系统已分离：老的 list_root_documents / read_doc_markdown 等
// db-based 自由函数已删除。agent 不再直接操作知识库；如需读写，走 daemon API
// 或独立的注入层（见模块顶部 prompt.rs 说明）。
