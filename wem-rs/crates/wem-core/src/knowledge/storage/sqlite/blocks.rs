//! BlockStore 实现 —— 块 CRUD + 定位创建 + 整文档替换

use rusqlite::params;

use wem_protocol::knowledge::{Block, BlockProperties, BlockType, MoveTarget};

use super::super::{BlockStore, StoreError, StoreEvent};
use super::now_epoch_millis;
use super::position::compute_position;
use super::tree_index::{rebuild_tree_index, rebuild_tree_index_impl};

// ─── Block ↔ SQL row ─────────────────────────────────────────────

fn block_to_params(block: &Block, sort: &str) -> Vec<Box<dyn rusqlite::types::ToSql>> {
    let properties = serde_json::to_string(&block.properties).unwrap_or_else(|_| "{}".into());
    vec![
        Box::new(block.block_id.clone()),
        Box::new(block.doc_id.clone()),
        Box::new(block.block_type.as_str().to_string()),
        Box::new(block.content.clone()),
        Box::new(properties),
        Box::new(block.ref_id.clone()),
        Box::new(sort.to_string()),
        Box::new(block.indent as i64),
        Box::new(block.created.clone()),
        Box::new(block.modified.clone()),
        Box::new(block.author.clone()),
    ]
}

pub(super) fn row_to_block(row: &rusqlite::Row) -> rusqlite::Result<Block> {
    let properties_str: String = row.get("properties")?;
    let bt_str: String = row.get("block_type")?;
    Ok(Block {
        block_id: row.get("block_id")?,
        doc_id: row.get("doc_id")?,
        block_type: BlockType::from_tag(&bt_str).unwrap_or(BlockType::Paragraph),
        content: row.get("content")?,
        properties: serde_json::from_str(&properties_str).unwrap_or_default(),
        ref_id: row.get("ref_id")?,
        indent: row.get::<_, i64>("indent")?.max(0) as u32,
        created: row.get("created")?,
        modified: row.get("modified")?,
        author: row.get("author")?,
    })
}

// ─── 定位创建 + 整文档替换（超越 trait 的高层操作）──────────────

impl super::SqliteStore {
    /// 创建块并定位（平铺语义）：
    /// - `after`/`before` 给出时插到指定块的后/前（中点法 sort）
    /// - 都不给：append 到文档末尾
    ///
    /// 编排「校验定位目标 → create_block → move_block → 回读最终 sort」，
    /// 供 RPC（daemon）与 agent 工具共用；先校验避免落库后 move 失败残留块。
    /// 返回落库后的最终块（含定位后的真实 sort）。
    pub fn create_block_at(
        &self,
        block: &Block,
        after: Option<&str>,
        before: Option<&str>,
    ) -> Result<Block, StoreError> {
        // 校验定位目标存在（不存在则整单失败，不留半成品）
        if let Some(sib) = after.or(before)
            && self.get_block(&block.doc_id, sib)?.is_none() {
                return Err(StoreError::BlockNotFound(sib.to_string()));
            }
        self.create_block(block)?;
        if let Some(sibling) = after {
            self.move_block(&block.doc_id, &block.block_id, MoveTarget::After(sibling.to_string()))?;
        } else if let Some(sibling) = before {
            self.move_block(&block.doc_id, &block.block_id, MoveTarget::Before(sibling.to_string()))?;
        }
        // 回读获取定位后的真实 sort（调用方按 sort 渲染顺序）
        self.get_block(&block.doc_id, &block.block_id)?
            .ok_or_else(|| StoreError::BlockNotFound(block.block_id.clone()))
    }

    /// 原子替换整个文档的块：单事务内删除旧块 + 写入新块 + 只重建一次索引。
    /// 供 Markdown 编辑器保存（save_edit 全量重写）使用——避免逐块 autocommit
    /// 的 O(n²) 索引重建，且中途失败自动回滚（不丢块）。
    pub fn replace_doc_blocks(&self, doc_id: &str, blocks: &[Block]) -> Result<(), StoreError> {
        let mut conn = self.conn();
        let tx = conn
            .transaction()
            .map_err(|e| StoreError::Db(format!("replace_doc_blocks tx: {e}")))?;
        // 清空旧块 + FTS（同一文档）
        tx.execute(
            "DELETE FROM knowledge_blocks WHERE doc_id = ?1",
            params![doc_id],
        )
        .map_err(|e| StoreError::Db(format!("replace delete blocks: {e}")))?;
        tx.execute(
            "DELETE FROM knowledge_blocks_fts WHERE doc_id = ?1",
            params![doc_id],
        )
        .map_err(|e| StoreError::Db(format!("replace delete fts: {e}")))?;
        // 写入新块（保留输入顺序的 sort，按序追加）
        for b in blocks {
            let sort = compute_position(&tx, &b.doc_id, None, None)?;
            tx.execute(
                "INSERT INTO knowledge_blocks (block_id, doc_id, block_type, content, properties, ref_id, sort, indent, created, modified, author)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                rusqlite::params_from_iter(block_to_params(b, &sort).iter().map(|p| p.as_ref())),
            )
            .map_err(|e| StoreError::Db(format!("replace insert: {e}")))?;
            if Self::is_indexable(&b.block_type) {
                tx.execute(
                    "INSERT INTO knowledge_blocks_fts (block_id, doc_id, content) VALUES (?1, ?2, ?3)",
                    params![b.block_id, b.doc_id, b.content.as_deref().unwrap_or("")],
                )
                .map_err(|e| StoreError::Db(format!("replace insert fts: {e}")))?;
            }
        }
        // 索引只重建一次（事务内复用事务体，不再嵌套 BEGIN）
        rebuild_tree_index_impl(&tx, doc_id)?;
        tx.commit()
            .map_err(|e| StoreError::Db(format!("replace_doc_blocks commit: {e}")))?;
        // 整文档替换：发一条 block 级变更（block_id 空），前端 refetch 整文档
        self.emit(StoreEvent::BlockUpdated { doc_id: doc_id.to_string(), block_id: String::new() });
        Ok(())
    }
}

// ─── BlockStore ─────────────────────────────────────────────────

impl BlockStore for super::SqliteStore {
    fn create_block(&self, block: &Block) -> Result<(), StoreError> {
        let conn = self.conn();
        // 平铺：默认 append 到文档末尾（定位创建走 create_block_at）
        let sort = compute_position(&conn, &block.doc_id, None, None)?;
        conn.execute(
            "INSERT INTO knowledge_blocks (block_id, doc_id, block_type, content, properties, ref_id, sort, indent, created, modified, author)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            rusqlite::params_from_iter(block_to_params(block, &sort).iter().map(|p| p.as_ref())),
        )
        .map_err(|e| StoreError::Db(format!("create_block: {e}")))?;
        // 维护 FTS 索引（只索引有文本内容的块，跳过图片/表格等非文本类型）
        if Self::is_indexable(&block.block_type) {
            conn.execute(
                "INSERT INTO knowledge_blocks_fts (block_id, doc_id, content) VALUES (?1, ?2, ?3)",
                params![block.block_id, block.doc_id, block.content.as_deref().unwrap_or("")],
            )
            .map_err(|e| StoreError::Db(format!("FTS insert: {e}")))?;
        }
        // 重建派生索引（标题/缩进可能变化）
        rebuild_tree_index(&conn, &block.doc_id)?;
        self.emit(StoreEvent::BlockCreated { block: block.clone() });
        Ok(())
    }

    fn get_block(&self, doc_id: &str, block_id: &str) -> Result<Option<Block>, StoreError> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare("SELECT * FROM knowledge_blocks WHERE doc_id = ?1 AND block_id = ?2")
            .map_err(|e| StoreError::Db(e.to_string()))?;
        let mut rows = stmt
            .query_map(params![doc_id, block_id], row_to_block)
            .map_err(|e| StoreError::Db(e.to_string()))?;
        rows.next().transpose().map_err(|e| StoreError::Db(e.to_string()))
    }

    fn update_block(
        &self,
        doc_id: &str,
        block_id: &str,
        block_type: Option<BlockType>,
        content: Option<&str>,
        properties: Option<&BlockProperties>,
    ) -> Result<(), StoreError> {
        let conn = self.conn();
        let now = now_epoch_millis();
        if let Some(bt) = block_type {
            conn.execute(
                "UPDATE knowledge_blocks SET block_type = ?3, modified = ?4 WHERE doc_id = ?1 AND block_id = ?2",
                params![doc_id, block_id, bt.as_str(), now],
            ).map_err(|e| StoreError::Db(e.to_string()))?;
        }
        if let Some(c) = content {
            conn.execute(
                "UPDATE knowledge_blocks SET content = ?3, modified = ?4 WHERE doc_id = ?1 AND block_id = ?2",
                params![doc_id, block_id, c, now],
            ).map_err(|e| StoreError::Db(e.to_string()))?;
            self.refresh_fts_row(&conn, doc_id, block_id, c)?;
        }
        if let Some(props) = properties {
            let json = serde_json::to_string(props).map_err(|e| StoreError::Loro(e.to_string()))?;
            conn.execute(
                "UPDATE knowledge_blocks SET properties = ?3, modified = ?4 WHERE doc_id = ?1 AND block_id = ?2",
                params![doc_id, block_id, json, now],
            ).map_err(|e| StoreError::Db(e.to_string()))?;
        }
        // type/content/properties 变化都可能影响树结构（标题区间/列表嵌套/hpath）→ 重建
        rebuild_tree_index(&conn, doc_id)?;
        self.emit(StoreEvent::BlockUpdated { doc_id: doc_id.to_string(), block_id: block_id.to_string() });
        Ok(())
    }

    fn update_block_content(&self, doc_id: &str, block_id: &str, content: &str) -> Result<(), StoreError> {
        let conn = self.conn();
        let now = now_epoch_millis();
        conn.execute(
            "UPDATE knowledge_blocks SET content = ?3, modified = ?4 WHERE doc_id = ?1 AND block_id = ?2",
            params![doc_id, block_id, content, now],
        ).map_err(|e| StoreError::Db(e.to_string()))?;
        self.refresh_fts_row(&conn, doc_id, block_id, content)?;
        // 内容变化 → hpath 可能变 → 重建派生索引
        rebuild_tree_index(&conn, doc_id)?;
        self.emit(StoreEvent::BlockUpdated { doc_id: doc_id.to_string(), block_id: block_id.to_string() });
        Ok(())
    }

    fn move_block(&self, doc_id: &str, block_id: &str, target: MoveTarget) -> Result<(), StoreError> {
        let conn = self.conn();
        let now = now_epoch_millis();
        // 平铺语义：只重排线性 sort（before/after 中点法）
        let (after, before) = match &target {
            MoveTarget::After(sibling) => (Some(sibling.as_str()), None),
            MoveTarget::Before(sibling) => (None, Some(sibling.as_str())),
        };
        let new_sort = compute_position(&conn, doc_id, after, before)?;
        conn.execute(
            "UPDATE knowledge_blocks SET sort = ?3, modified = ?4 WHERE doc_id = ?1 AND block_id = ?2",
            params![doc_id, block_id, new_sort, now],
        ).map_err(|e| StoreError::Db(e.to_string()))?;
        rebuild_tree_index(&conn, doc_id)?;
        self.emit(StoreEvent::BlockUpdated { doc_id: doc_id.to_string(), block_id: block_id.to_string() });
        Ok(())
    }

    fn set_block_indent(&self, doc_id: &str, block_id: &str, indent: u32) -> Result<(), StoreError> {
        let conn = self.conn();
        let now = now_epoch_millis();
        conn.execute(
            "UPDATE knowledge_blocks SET indent = ?3, modified = ?4 WHERE doc_id = ?1 AND block_id = ?2",
            params![doc_id, block_id, indent as i64, now],
        )
        .map_err(|e| StoreError::Db(e.to_string()))?;
        // 缩进变化 → 列表树结构变化 → 重建派生索引
        rebuild_tree_index(&conn, doc_id)?;
        self.emit(StoreEvent::BlockUpdated { doc_id: doc_id.to_string(), block_id: block_id.to_string() });
        Ok(())
    }

    fn delete_block(&self, doc_id: &str, block_id: &str) -> Result<(), StoreError> {
        let conn = self.conn();
        // 平铺：无物理子孙，只删自身
        conn.execute(
            "DELETE FROM knowledge_blocks WHERE doc_id = ?1 AND block_id = ?2",
            params![doc_id, block_id],
        ).map_err(|e| StoreError::Db(e.to_string()))?;
        conn.execute(
            "DELETE FROM knowledge_blocks_fts WHERE block_id = ?1",
            params![block_id],
        ).map_err(|e| StoreError::Db(e.to_string()))?;
        rebuild_tree_index(&conn, doc_id)?;
        self.emit(StoreEvent::BlockDeleted { doc_id: doc_id.to_string(), block_id: block_id.to_string() });
        Ok(())
    }

    fn list_blocks(&self, doc_id: &str) -> Result<Vec<Block>, StoreError> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare("SELECT * FROM knowledge_blocks WHERE doc_id = ?1 ORDER BY sort")
            .map_err(|e| StoreError::Db(e.to_string()))?;
        let rows = stmt
            .query_map(params![doc_id], row_to_block)
            .map_err(|e| StoreError::Db(e.to_string()))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| StoreError::Db(e.to_string()))?);
        }
        Ok(out)
    }
}

// ─── FTS 行维护 ──────────────────────────────────────────────────

/// 内容更新路径的 FTS 同步（update_block / update_block_content 共用）。
/// 先删后插（FTS5 无 UPSERT），按当前块类型决定是否重建索引行。
impl super::SqliteStore {
    fn refresh_fts_row(
        &self,
        conn: &rusqlite::Connection,
        doc_id: &str,
        block_id: &str,
        content: &str,
    ) -> Result<(), StoreError> {
        conn.execute(
            "DELETE FROM knowledge_blocks_fts WHERE block_id = ?1",
            params![block_id],
        )
        .map_err(|e| StoreError::Db(e.to_string()))?;
        // 只有文本类块才重建索引
        let bt_str: String = conn
            .query_row(
                "SELECT block_type FROM knowledge_blocks WHERE doc_id = ?1 AND block_id = ?2",
                params![doc_id, block_id],
                |row| row.get(0),
            )
            .map_err(|e| StoreError::Db(e.to_string()))?;
        let bt = BlockType::from_tag(&bt_str).unwrap_or(BlockType::Paragraph);
        if Self::is_indexable(&bt) {
            conn.execute(
                "INSERT INTO knowledge_blocks_fts (block_id, doc_id, content) VALUES (?1, ?2, ?3)",
                params![block_id, doc_id, content],
            )
            .map_err(|e| StoreError::Db(e.to_string()))?;
        }
        Ok(())
    }
}
