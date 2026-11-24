//! DocumentStore 实现 —— 文档树 CRUD + 级联删除

use rusqlite::{Connection, params};

use wem_protocol::knowledge::Document;

use super::super::{DocumentStore, StoreError, StoreEvent};
use super::now_epoch_millis;

// ─── Document ↔ SQL row ─────────────────────────────────────────

fn doc_to_params(doc: &Document) -> Vec<Box<dyn rusqlite::types::ToSql>> {
    let file_ids = serde_json::to_string(&doc.file_ids).unwrap_or_else(|_| "[]".into());
    let tags = serde_json::to_string(&doc.tags).unwrap_or_else(|_| "[]".into());
    vec![
        Box::new(doc.doc_id.clone()),
        Box::new(doc.title.clone()),
        Box::new(doc.icon.clone()),
        Box::new(doc.parent_doc_id.clone()),
        Box::new(file_ids),
        Box::new(tags),
        Box::new(doc.created.clone()),
        Box::new(doc.modified.clone()),
        Box::new(doc.author.clone()),
        Box::new(doc.permission.clone()),
    ]
}

fn row_to_doc(row: &rusqlite::Row) -> rusqlite::Result<Document> {
    let file_ids_str: String = row.get("file_ids")?;
    let tags_str: String = row.get("tags")?;
    Ok(Document {
        doc_id: row.get("doc_id")?,
        title: row.get("title")?,
        icon: row.get("icon")?,
        parent_doc_id: row.get("parent_doc_id")?,
        file_ids: serde_json::from_str(&file_ids_str).unwrap_or_default(),
        tags: serde_json::from_str(&tags_str).unwrap_or_default(),
        created: row.get("created")?,
        modified: row.get("modified")?,
        author: row.get("author")?,
        permission: row.get("permission")?,
    })
}

// ─── DocumentStore ───────────────────────────────────────────────

impl DocumentStore for super::SqliteStore {
    fn create_document(&self, doc: &Document) -> Result<(), StoreError> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO knowledge_documents (doc_id, title, icon, parent_doc_id, file_ids, tags, created, modified, author, permission)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            rusqlite::params_from_iter(doc_to_params(doc).iter().map(|p| p.as_ref())),
        )
        .map_err(|e| StoreError::Db(format!("create_document: {e}")))?;
        self.emit(StoreEvent::DocumentCreated {
            document: doc.clone(),
        });
        Ok(())
    }

    fn get_document(&self, doc_id: &str) -> Result<Option<Document>, StoreError> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare("SELECT * FROM knowledge_documents WHERE doc_id = ?1")
            .map_err(|e| StoreError::Db(e.to_string()))?;
        let mut rows = stmt
            .query_map(params![doc_id], row_to_doc)
            .map_err(|e| StoreError::Db(e.to_string()))?;
        rows.next()
            .transpose()
            .map_err(|e| StoreError::Db(e.to_string()))
    }

    fn list_all_documents(&self) -> Result<Vec<Document>, StoreError> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare("SELECT * FROM knowledge_documents ORDER BY modified DESC")
            .map_err(|e| StoreError::Db(e.to_string()))?;
        let rows = stmt
            .query_map([], row_to_doc)
            .map_err(|e| StoreError::Db(e.to_string()))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| StoreError::Db(e.to_string()))?);
        }
        Ok(out)
    }

    fn rename_document(&self, doc_id: &str, title: &str) -> Result<(), StoreError> {
        let conn = self.conn();
        let now = now_epoch_millis();
        conn.execute(
            "UPDATE knowledge_documents SET title = ?2, modified = ?3 WHERE doc_id = ?1",
            params![doc_id, title, now],
        )
        .map_err(|e| StoreError::Db(e.to_string()))?;
        self.emit(StoreEvent::DocumentUpdated {
            doc_id: doc_id.to_string(),
        });
        Ok(())
    }

    fn move_document(&self, doc_id: &str, new_parent: Option<&str>) -> Result<(), StoreError> {
        let conn = self.conn();
        // 校验新父存在 + 防环：new_parent 不能是自身或子孙（否则文档树成环，
        // 后续 delete_document 级联遍历会无限循环）
        if let Some(p) = new_parent {
            if p == doc_id {
                return Err(StoreError::ParentNotFound(p.to_string()));
            }
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM knowledge_documents WHERE doc_id = ?1)",
                    params![p],
                    |row| row.get(0),
                )
                .map_err(|e| StoreError::Db(e.to_string()))?;
            if !exists {
                return Err(StoreError::ParentNotFound(p.to_string()));
            }
            let descendants = collect_doc_descendants(&conn, doc_id)?;
            if descendants.iter().any(|d| d == p) {
                return Err(StoreError::ParentNotFound(p.to_string()));
            }
        }
        let now = now_epoch_millis();
        conn.execute(
            "UPDATE knowledge_documents SET parent_doc_id = ?2, modified = ?3 WHERE doc_id = ?1",
            params![doc_id, new_parent, now],
        )
        .map_err(|e| StoreError::Db(e.to_string()))?;
        self.emit(StoreEvent::DocumentUpdated {
            doc_id: doc_id.to_string(),
        });
        Ok(())
    }

    /// 删文档并级联清理它的块、FTS、派生索引。
    ///
    /// 这几张表之间没有外键约束（见 repo/schema.rs 模块文档「外键与级联」），
    /// 级联全靠这里逐表 DELETE：漏一张就留下查不到父的孤儿行
    fn delete_document(&self, doc_id: &str) -> Result<(), StoreError> {
        let conn = self.conn();
        // 级联删：root 自身 + 所有子孙文档（collect_doc_descendants 不含 root，需手动补上）
        let mut to_delete = collect_doc_descendants(&conn, doc_id)?;
        to_delete.push(doc_id.to_string());
        for id in &to_delete {
            conn.execute(
                "DELETE FROM knowledge_documents WHERE doc_id = ?1",
                params![id],
            )
            .map_err(|e| StoreError::Db(e.to_string()))?;
            conn.execute(
                "DELETE FROM knowledge_blocks WHERE doc_id = ?1",
                params![id],
            )
            .map_err(|e| StoreError::Db(e.to_string()))?;
            // 同步清 FTS + 派生索引，避免孤儿索引命中已删除的块
            conn.execute(
                "DELETE FROM knowledge_blocks_fts WHERE doc_id = ?1",
                params![id],
            )
            .map_err(|e| StoreError::Db(e.to_string()))?;
            conn.execute(
                "DELETE FROM block_tree_index WHERE doc_id = ?1",
                params![id],
            )
            .map_err(|e| StoreError::Db(e.to_string()))?;
        }
        self.emit(StoreEvent::DocumentDeleted {
            doc_id: doc_id.to_string(),
        });
        Ok(())
    }
}

// ─── 文档树遍历 ──────────────────────────────────────────────────

/// 收集文档的所有子孙 id（不含 root；DFS + visited 防环）
fn collect_doc_descendants(conn: &Connection, root: &str) -> Result<Vec<String>, StoreError> {
    let mut all: Vec<String> = Vec::new();
    let mut stack: Vec<String> = vec![root.to_string()];
    // visited 防环：文档树成环（脏数据/未校验的 move）时避免无限循环
    let mut visited = std::collections::HashSet::new();
    visited.insert(root.to_string());
    while let Some(current) = stack.pop() {
        if current != root {
            all.push(current.clone());
        }
        let mut stmt = conn
            .prepare("SELECT doc_id FROM knowledge_documents WHERE parent_doc_id = ?1")
            .map_err(|e| StoreError::Db(e.to_string()))?;
        let children: Vec<String> = stmt
            .query_map(params![current], |row| row.get(0))
            .map(|rows| rows.filter_map(|r| r.ok()).collect())
            .map_err(|e| StoreError::Db(e.to_string()))?;
        for c in children {
            // 仅未访问过的子节点入栈（环在遍历层就被截断）
            if visited.insert(c.clone()) {
                stack.push(c);
            }
        }
    }
    Ok(all)
}
