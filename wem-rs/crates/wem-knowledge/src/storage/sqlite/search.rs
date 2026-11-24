//! 全文搜索 + 类型查询 —— FTS5 主通道 + LIKE 子串兜底
//!
//! 双通道设计：unicode61 分词器对中文按整串 token 切分，子串搜索
//! （如搜"记忆"命中"记忆系统…"）走 FTS 会漏。因此 FTS 精确命中在前，
//! LIKE %kw% 子串兜底在后，按 block_id 去重合并。

use rusqlite::params;

use wem_protocol::knowledge::{Block, BlockType};

use super::super::StoreError;
use super::blocks::row_to_block;

impl super::SqliteStore {
    /// 判断块类型是否参与全文索引（有可读文本内容的叶子/容器块才索引）。
    /// FTS 行维护（写入/删除）共用此判断，保证增删两侧口径一致。
    pub(super) fn is_indexable(bt: &BlockType) -> bool {
        use BlockType::*;
        matches!(
            bt,
            Paragraph | Heading | CodeBlock | MathBlock | Blockquote | Callout | ListItem
        )
    }

    /// 全文搜索块内容（FTS5 + LIKE 兜底）。返回匹配的 Block 列表（按相关度降序）。
    ///
    /// - 跨文档搜索：doc_id = None 时搜整个知识库
    /// - 限定文档：doc_id = Some(id) 时只搜该文档
    /// - limit 控制返回数量上限
    pub fn search_blocks(
        &self,
        query: &str,
        doc_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Block>, StoreError> {
        let conn = self.conn();
        let mut out: Vec<Block> = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

        // ── ① FTS5 精确命中（英文分词/精确 token，走索引）──────────
        // 用户输入可能含 FTS 语法字符（*、" 等），MATCH 会语法错误 → 静默降级
        let fts_sql = if doc_id.is_some() {
            r#"SELECT b.* FROM knowledge_blocks_fts f
               JOIN knowledge_blocks b ON f.block_id = b.block_id
               WHERE f.content MATCH ?1 AND f.doc_id = ?2
               ORDER BY rank LIMIT ?3"#
        } else {
            r#"SELECT b.* FROM knowledge_blocks_fts f
               JOIN knowledge_blocks b ON f.block_id = b.block_id
               WHERE f.content MATCH ?1
               ORDER BY rank LIMIT ?2"#
        };
        if let Ok(mut stmt) = conn.prepare(fts_sql) {
            let fts_rows = if let Some(did) = doc_id {
                stmt.query_map(params![query, did, limit as i64], row_to_block)
            } else {
                stmt.query_map(params![query, limit as i64], row_to_block)
            };
            if let Ok(rows) = fts_rows {
                for r in rows {
                    if let Ok(b) = r
                        && seen.insert(b.block_id.clone())
                    {
                        out.push(b);
                    }
                }
            }
        }

        // ── ② LIKE 子串兜底（中文等 unicode61 无法分词的场景）─────
        // 转义 LIKE 通配符，避免用户输入 %/_ 干扰；FTS 已命中的去重跳过
        let escaped = query
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let pattern = format!("%{escaped}%");
        let like_sql = if doc_id.is_some() {
            r#"SELECT * FROM knowledge_blocks
               WHERE content LIKE ?1 ESCAPE '\' AND doc_id = ?2
               LIMIT ?3"#
        } else {
            r#"SELECT * FROM knowledge_blocks
               WHERE content LIKE ?1 ESCAPE '\'
               LIMIT ?2"#
        };
        if let Ok(mut stmt) = conn.prepare(like_sql) {
            let like_rows = if let Some(did) = doc_id {
                stmt.query_map(params![pattern, did, limit as i64], row_to_block)
            } else {
                stmt.query_map(params![pattern, limit as i64], row_to_block)
            };
            if let Ok(rows) = like_rows {
                for r in rows {
                    if let Ok(b) = r
                        && seen.insert(b.block_id.clone())
                    {
                        out.push(b);
                    }
                }
            }
        }

        out.truncate(limit);
        Ok(out)
    }

    /// 按块类型查（限定文档内）—— Agent 读知识库时的常用查询
    pub fn list_blocks_by_type(
        &self,
        doc_id: &str,
        block_type: BlockType,
    ) -> Result<Vec<Block>, StoreError> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare(
                "SELECT * FROM knowledge_blocks WHERE doc_id = ?1 AND block_type = ?2 ORDER BY sort",
            )
            .map_err(|e| StoreError::Db(e.to_string()))?;
        let rows = stmt
            .query_map(params![doc_id, block_type.as_str()], row_to_block)
            .map_err(|e| StoreError::Db(e.to_string()))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| StoreError::Db(e.to_string()))?);
        }
        Ok(out)
    }
}
