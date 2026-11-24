//! 派生索引重建 —— 标题区间/列表缩进推导树结构（parent/level/hpath）
//!
//! block_tree_index 是从块数据派生的可重建索引：标题块划分区间、列表块按缩进
//! 嵌套，普通块打断列表。写入路径（create/update/move/delete）调用方重建。

use rusqlite::{Connection, params};

use wem_protocol::knowledge::{Block, BlockType};

use super::super::StoreError;
use super::blocks::row_to_block;

impl super::SqliteStore {
    /// 惰性检查并重建缺失的派生索引（block_tree_index）。
    /// 按文档粒度检测"有块但缺索引"（含部分缺失），只重建缺的文档，避免每次启动全扫。
    pub(super) fn ensure_tree_indexes(&self) {
        let conn = self.conn();
        // 有块但索引表无对应行 → 该文档索引缺失（部分缺失也能检出）
        let missing: Vec<String> = match conn.prepare(
            "SELECT DISTINCT b.doc_id FROM knowledge_blocks b
             LEFT JOIN block_tree_index i ON b.doc_id = i.doc_id
             WHERE i.doc_id IS NULL",
        ) {
            Ok(mut stmt) => stmt
                .query_map([], |r| r.get(0))
                .map(|rows| rows.filter_map(|r| r.ok()).collect())
                .unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        if !missing.is_empty() {
            tracing::warn!("{} 个文档缺派生索引，重建...", missing.len());
            for doc_id in missing {
                if let Err(e) = rebuild_tree_index(&conn, &doc_id) {
                    tracing::error!("重建索引失败 doc={doc_id}: {e}");
                }
            }
        }
    }
}

/// 重建单篇文档的派生索引（标题区间 + 列表缩进 → parent/level/hpath）。
///
/// 算法：
/// - heading_stack：同级/更高级标题弹出；区间内后续块挂到栈顶标题
/// - list_stack：缩进推导嵌套；普通块清空列表栈（打断列表）
///
/// 写入 block_tree_index，幂等（先清该文档旧索引）。
///
/// 必须接收调用方持有的 conn（不内部加锁）——写入操作先拿锁后
/// 调用本函数，内部再 self.conn() 会对同一 Mutex 二次加锁死锁。
pub(super) fn rebuild_tree_index(conn: &Connection, doc_id: &str) -> Result<(), StoreError> {
    // 整个重建包在一个事务里：整篇文档一次提交，避免逐条 INSERT 的 fsync 开销
    conn.execute("BEGIN TRANSACTION", [])
        .map_err(|e| StoreError::Db(format!("rebuild_tree_index BEGIN: {e}")))?;

    // 事务体：清旧索引 + 逐块推导重插（错误经 ? 返回，统一 ROLLBACK）
    let result = rebuild_tree_index_impl(conn, doc_id);

    // 事务收尾：成功 COMMIT，失败 ROLLBACK（避免残留半写状态）
    match result {
        Ok(()) => conn
            .execute("COMMIT", [])
            .map(|_| ())
            .map_err(|e| StoreError::Db(format!("rebuild_tree_index COMMIT: {e}"))),
        Err(e) => {
            conn.execute("ROLLBACK", []).ok();
            Err(e)
        }
    }
}

/// 重建派生索引的事务体（不含事务控制）：调用方负责 BEGIN/COMMIT。
pub(super) fn rebuild_tree_index_impl(conn: &Connection, doc_id: &str) -> Result<(), StoreError> {
    let blocks: Vec<Block> = {
        let mut stmt = conn
            .prepare("SELECT * FROM knowledge_blocks WHERE doc_id = ?1 ORDER BY sort")
            .map_err(|e| StoreError::Db(e.to_string()))?;
        let rows = stmt
            .query_map(params![doc_id], row_to_block)
            .map_err(|e| StoreError::Db(e.to_string()))?;
        rows.filter_map(|r| r.ok()).collect()
    };

    // 按 doc_id 清整篇文档索引（不依赖 blocks 存在，孤儿索引也能清掉）
    conn.execute(
        "DELETE FROM block_tree_index WHERE doc_id = ?1",
        params![doc_id],
    )
    .map_err(|e| StoreError::Db(e.to_string()))?;

    // 标题栈（level, id, hpath）、列表栈（indent, id, hpath）
    let mut heading_stack: Vec<(u32, String, String)> = Vec::new();
    let mut list_stack: Vec<(u32, String, String)> = Vec::new();

    let mut insert_stmt = conn
        .prepare("INSERT INTO block_tree_index (block_id, doc_id, parent_id, level, hpath) VALUES (?1, ?2, ?3, ?4, ?5)")
        .map_err(|e| StoreError::Db(e.to_string()))?;

    for block in &blocks {
        let first_line = block
            .content
            .as_deref()
            .unwrap_or("")
            .lines()
            .next()
            .unwrap_or("");
        // hpath 分段（首行内容，截断避免过长）
        let seg: String = first_line.chars().take(40).collect();
        let seg = if seg.is_empty() {
            block.block_type.as_str().to_string()
        } else {
            seg
        };

        let mut parent_id: Option<String> = None;
        let mut level: u32 = 0;
        let hpath: String;

        match block.block_type {
            BlockType::Heading => {
                // level 从 properties 读（默认 1）
                let lvl = block
                    .properties
                    .get("level")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1)
                    .clamp(1, 6) as u32;
                // 弹出同级或更高级标题（保持栈顶 level < lvl）
                while let Some((s, _, _)) = heading_stack.last() {
                    if *s >= lvl {
                        heading_stack.pop();
                    } else {
                        break;
                    }
                }
                parent_id = heading_stack.last().map(|(_, id, _)| id.clone());
                level = lvl;
                hpath = match &parent_id {
                    Some(_) => {
                        let ph = heading_stack
                            .last()
                            .map(|(_, _, h)| h.clone())
                            .unwrap_or_default();
                        format!("{ph}/{seg}")
                    }
                    None => format!("/{seg}"),
                };
                list_stack.clear(); // 新标题段，列表上下文重置
                heading_stack.push((lvl, block.block_id.clone(), hpath.clone()));
            }
            BlockType::ListItem | BlockType::List => {
                let indent = block.indent;
                // 弹出 indent >= 当前 的列表项
                while let Some((s, _, _)) = list_stack.last() {
                    if *s >= indent {
                        list_stack.pop();
                    } else {
                        break;
                    }
                }
                if let Some((_, id, h)) = list_stack.last() {
                    parent_id = Some(id.clone());
                    hpath = format!("{h}/{seg}");
                } else if let Some((_, id, h)) = heading_stack.last() {
                    parent_id = Some(id.clone());
                    hpath = format!("{h}/{seg}");
                } else {
                    hpath = format!("/{seg}");
                }
                level = indent;
                list_stack.push((indent, block.block_id.clone(), hpath.clone()));
            }
            _ => {
                // 普通块打断列表层级
                list_stack.clear();
                if let Some((l, id, h)) = heading_stack.last() {
                    parent_id = Some(id.clone());
                    level = *l;
                    hpath = format!("{h}/{seg}");
                } else {
                    hpath = format!("/{seg}");
                }
            }
        }

        insert_stmt
            .execute(rusqlite::params![
                block.block_id,
                doc_id,
                parent_id,
                level,
                hpath
            ])
            .map_err(|e| StoreError::Db(format!("插入派生索引失败: {e}")))?;
    }
    Ok(())
}
