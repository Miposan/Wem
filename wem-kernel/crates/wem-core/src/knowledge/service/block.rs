//! Block 领域服务
//!
//! 封装 block 的领域逻辑（生成 block_id / 时间戳，调 [`BlockStore`]）。

use std::sync::Arc;

use chrono::Utc;
use uuid::Uuid;

use crate::knowledge::model::{Block, BlockProperties, BlockType};
use crate::knowledge::storage::{BlockStore, StoreError};

/// Block 领域服务
pub struct BlockService {
    store: Arc<dyn BlockStore>,
}

impl BlockService {
    pub fn new(store: Arc<dyn BlockStore>) -> Self {
        Self { store }
    }

    /// 创建 block（自动生成 block_id / 时间戳；叶子块给空 content）
    pub fn create(
        &self,
        doc_id: &str,
        block_type: BlockType,
        parent_block_id: Option<&str>,
        author: &str,
    ) -> Result<Block, StoreError> {
        let now = Utc::now().to_rfc3339();
        let block = Block {
            block_id: Uuid::new_v4().to_string(),
            block_type,
            properties: Default::default(),
            content: if block_type.is_leaf() { Some(String::new()) } else { None },
            ref_id: None,
            parent_block_id: parent_block_id.map(String::from),
            doc_id: doc_id.to_string(),
            created: now.clone(),
            modified: now,
            author: author.to_string(),
        };
        self.store.create_block(&block)?;
        Ok(block)
    }

    pub fn get(&self, doc_id: &str, block_id: &str) -> Result<Option<Block>, StoreError> {
        self.store.get_block(doc_id, block_id)
    }

    pub fn update_content(&self, doc_id: &str, block_id: &str, content: &str) -> Result<(), StoreError> {
        self.store.update_block_content(doc_id, block_id, content)
    }

    pub fn move_block(&self, doc_id: &str, block_id: &str, new_parent: Option<&str>) -> Result<(), StoreError> {
        self.store.move_block(doc_id, block_id, new_parent)
    }

    pub fn delete(&self, doc_id: &str, block_id: &str) -> Result<(), StoreError> {
        self.store.delete_block(doc_id, block_id)
    }

    pub fn list(&self, doc_id: &str) -> Result<Vec<Block>, StoreError> {
        self.store.list_blocks(doc_id)
    }

    /// 更新 properties（结构化属性，如 heading 级别、list 标记等）
    pub fn update_properties(
        &self,
        doc_id: &str,
        block_id: &str,
        props: &BlockProperties,
    ) -> Result<(), StoreError> {
        self.store.update_block_properties(doc_id, block_id, props)
    }
}
