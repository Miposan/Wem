//! SQLite 主存储 —— 知识库的本地权威数据模型。
//!
//! `SqliteStore` 直接实现 [`DocumentStore`] + [`BlockStore`] trait，
//! 是知识库的 **单一真相来源**。Loro 同步（见 [`super::loro_backend`]）
//! 是可选的多端协同插件，从本 store 的事件流派生 CRDT 状态。
//!
//! ## 设计原则
//!
//! - **本地操作直写 SQLite**：不经过 Loro
//! - **查询走 SQL 索引**：O(log n) 而非 O(n) 遍历
//! - **全文搜索走 FTS5**：`knowledge_blocks_fts` 虚拟表
//! - **多端协同时**：LoroSync 订阅本 store 的变更 → 生成 CRDT update → 发给远端
//!   → 收到远端 update → 解析 → 写回本 store

use rusqlite::{params, Connection};

use crate::knowledge::model::{Block, BlockProperties, BlockType, Document, MoveTarget};
use crate::repo::init::Db;

use super::{BlockStore, DocumentStore, StoreError, StoreEvent};

/// SQLite 主存储
pub struct SqliteStore {
    db: Db,
    /// 变更事件广播（订阅者：daemon → WS 转发给前端；未来 LoroSync → CRDT update）
    events: tokio::sync::broadcast::Sender<StoreEvent>,
}

impl SqliteStore {
    pub fn new(db: Db) -> Self {
        let (events, _) = tokio::sync::broadcast::channel(256);
        let store = Self { db, events };
        // 惰性全量重建派生索引：有块但索引表为空（新库/迁移后）时一次补齐
        store.ensure_tree_indexes();
        store
    }

    /// 订阅变更事件（daemon 转发给前端 / 未来 LoroSync 派生 update）
    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<StoreEvent> {
        self.events.subscribe()
    }

    /// 发出变更事件（无订阅者时静默忽略）
    fn emit(&self, ev: StoreEvent) {
        let _ = self.events.send(ev);
    }

    /// 惰性检查并重建缺失的派生索引（`block_tree_index`）。
    /// 按文档粒度检测"有块但缺索引"（含部分缺失），只重建缺的文档，避免每次启动全扫。
    fn ensure_tree_indexes(&self) {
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
                if let Err(e) = self.rebuild_tree_index(&conn, &doc_id) {
                    tracing::error!("重建索引失败 doc={doc_id}: {e}");
                }
            }
        }
    }

    /// 重建单篇文档的派生索引（标题区间 + 列表缩进 → parent/level/hpath）。
    ///
    /// 算法：
    /// - `heading_stack`：同级/更高级标题弹出；区间内后续块挂到栈顶标题
    /// - `list_stack`：缩进推导嵌套；普通块清空列表栈（打断列表）
    /// 写入 `block_tree_index`，幂等（先清该文档旧索引）。
    ///
    /// **必须接收调用方持有的 conn**（不内部加锁）——写入操作先拿锁后
    /// 调用本方法，内部再 `self.conn()` 会对同一 Mutex 二次加锁死锁。
    fn rebuild_tree_index(&self, conn: &Connection, doc_id: &str) -> Result<(), StoreError> {
        // 整个重建包在一个事务里：整篇文档一次提交，避免逐条 INSERT 的 fsync 开销
        conn.execute("BEGIN TRANSACTION", [])
            .map_err(|e| StoreError::Db(format!("rebuild_tree_index BEGIN: {e}")))?;

        // 事务体：清旧索引 + 逐块推导重插（错误经 ? 返回，统一 ROLLBACK）
        let result = Self::rebuild_tree_index_impl(conn, doc_id);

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
    /// 供 `rebuild_tree_index` 与 `replace_doc_blocks`（已在事务中）共用。
    fn rebuild_tree_index_impl(conn: &Connection, doc_id: &str) -> Result<(), StoreError> {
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
        conn.execute("DELETE FROM block_tree_index WHERE doc_id = ?1", params![doc_id])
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
            let seg = if seg.is_empty() { block.block_type.as_str().to_string() } else { seg };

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
                        .max(1)
                        .min(6) as u32;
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
                .execute(rusqlite::params![block.block_id, doc_id, parent_id, level, hpath])
                .map_err(|e| StoreError::Db(format!("插入派生索引失败: {e}")))?;
        }
        Ok(())
    }

    /// 判断块类型是否参与全文索引（有可读文本内容的叶子/容器块才索引）
    fn is_indexable(bt: &BlockType) -> bool {
        use BlockType::*;
        matches!(
            bt,
            Paragraph | Heading | CodeBlock | MathBlock | Blockquote | Callout | ListItem
        )
    }

    /// 全文搜索块内容（FTS5 + LIKE 兜底）。返回匹配的 Block 列表（按相关度降序）。
    ///
    /// - 跨文档搜索：`doc_id = None` 时搜整个知识库
    /// - 限定文档：`doc_id = Some(id)` 时只搜该文档
    /// - `limit` 控制返回数量上限
    ///
    /// 双通道设计：`unicode61` 分词器对中文按整串 token 切分，子串搜索
    /// （如搜"记忆"命中"记忆系统…"）走 FTS 会漏。因此 FTS 精确命中在前，
    /// `LIKE %kw%` 子串兜底在后，按 block_id 去重合并。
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
                    if let Ok(b) = r {
                        if seen.insert(b.block_id.clone()) {
                            out.push(b);
                        }
                    }
                }
            }
        }

        // ── ② LIKE 子串兜底（中文等 unicode61 无法分词的场景）─────
        // 转义 LIKE 通配符，避免用户输入 %/_ 干扰；FTS 已命中的去重跳过
        let escaped = query.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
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
                    if let Ok(b) = r {
                        if seen.insert(b.block_id.clone()) {
                            out.push(b);
                        }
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

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        crate::repo::init::lock_db(&self.db)
    }

    /// 计算新块的 fractional index 位置
    /// 计算文档级线性 sort（中点法）。
    ///
    /// 平铺语义：无物理父子，`sort` 是文档内全局线性序。
    /// - `after`/`before`：插到指定块的前/后（取目标 sort 与相邻 sort 的中点）
    /// - 都不给：append 到文档末尾（最大 sort 追加）
    fn compute_position(
        conn: &Connection,
        doc_id: &str,
        after: Option<&str>,
        before: Option<&str>,
    ) -> Result<String, StoreError> {
        if let Some(sibling) = after.or(before) {
            let is_after = after.is_some();
            // 目标块在文档内的线性 sort
            let target_pos: String = conn
                .query_row(
                    "SELECT sort FROM knowledge_blocks WHERE doc_id = ?1 AND block_id = ?2",
                    params![doc_id, sibling],
                    |row| row.get(0),
                )
                .map_err(|_| StoreError::BlockNotFound(sibling.to_string()))?;
            // 相邻块的 sort（后一个 / 前一个）
            let neighbor_pos: Option<String> = if is_after {
                conn.query_row(
                    "SELECT sort FROM knowledge_blocks WHERE doc_id = ?1 AND sort > ?2 ORDER BY sort ASC LIMIT 1",
                    params![doc_id, target_pos],
                    |row| row.get(0),
                )
                .ok()
            } else {
                conn.query_row(
                    "SELECT sort FROM knowledge_blocks WHERE doc_id = ?1 AND sort < ?2 ORDER BY sort DESC LIMIT 1",
                    params![doc_id, target_pos],
                    |row| row.get(0),
                )
                .ok()
            };
            if is_after {
                // 后插：取 [target, 下一个] 中点
                Ok(Self::mid_position(&target_pos, neighbor_pos.as_deref()))
            } else {
                // 前插：取 [前一个, target] 中点（mid_position 要求 lo < hi）
                Ok(Self::mid_position(
                    neighbor_pos.as_deref().unwrap_or("a"),
                    Some(&target_pos),
                ))
            }
        } else {
            // append 到末尾：文档级最大 sort 追加
            let max_pos: Option<String> = conn
                .query_row(
                    "SELECT MAX(sort) FROM knowledge_blocks WHERE doc_id = ?1",
                    params![doc_id],
                    |row| row.get(0),
                )
                .ok()
                .flatten();
            Ok(Self::next_position(max_pos.as_deref()))
        }
    }

    /// 生成两个已有 position 之间的中间值（lo < hi，按字节序比较）。
    ///
    /// 标准 fractional index 中点法，保证结果严格落在 (lo, hi) 内：
    /// - 一般：共享前缀后第一个不同字节取中点
    /// - lo 是 hi 的前缀（如 "a" 与 "a0"）：向 lo 追加一个严格小于 hi 当前字节的字符
    /// - 第一个不同字节相邻（如 "a0" 与 "a1"）：对 lo 剩余段递归 grow（lo+后缀恒 < hi，
    ///   因为首分位 l < l+1 已决定顺序）
    fn mid_position(lo: &str, hi: Option<&str>) -> String {
        let Some(hi) = hi else {
            return format!("{}n", lo);
        };
        let lo_bytes = lo.as_bytes();
        let hi_bytes = hi.as_bytes();
        // 共享前缀长度
        let mut i = 0;
        while i < lo_bytes.len() && i < hi_bytes.len() && lo_bytes[i] == hi_bytes[i] {
            i += 1;
        }
        let mut s = String::with_capacity(i + 2);
        s.push_str(&lo[..i]);
        // lo 是 hi 的前缀：追加严格小于 hi[i] 的字节
        if i == lo_bytes.len() {
            s.push(Self::small_below(hi_bytes[i]));
            return s;
        }
        // hi 是 lo 的前缀：按 lo < hi 不应发生，防御性 grow
        if i == hi_bytes.len() {
            return format!("{}n", lo);
        }
        let l = lo_bytes[i];
        let h = hi_bytes[i];
        if h - l >= 2 {
            s.push(((l as u32 + h as u32) / 2) as u8 as char);
            s
        } else {
            // 相邻字节：x = 前缀 + l + grow(lo_rest)；l < h 保证 x < hi
            s.push(l as char);
            s.push_str(&lo[i + 1..]);
            s.push('n');
            s
        }
    }

    /// 生成严格小于 `h` 的位置字节（h 为位置串字符，正常 >= '0'=0x30）
    fn small_below(h: u8) -> char {
        // 在可打印下限(0x20)与 h 之间取中点；h 接近下限时退到 h-1
        let b = if h > 0x22 { (0x20 + h) / 2 } else { h.saturating_sub(1) };
        b as char
    }

    /// 生成下一个 position（在最大值之后）
    fn next_position(max: Option<&str>) -> String {
        match max {
            Some(m) => format!("{}n", m),
            None => "a0".to_string(),
        }
    }
}

// ─── Document → SQL row ──────────────────────────────────────────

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

impl DocumentStore for SqliteStore {
    fn create_document(&self, doc: &Document) -> Result<(), StoreError> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO knowledge_documents (doc_id, title, icon, parent_doc_id, file_ids, tags, created, modified, author, permission)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            rusqlite::params_from_iter(doc_to_params(doc).iter().map(|p| p.as_ref())),
        )
        .map_err(|e| StoreError::Db(format!("create_document: {e}")))?;
        self.emit(StoreEvent::DocumentCreated { document: doc.clone() });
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
        Ok(rows.next().transpose().map_err(|e| StoreError::Db(e.to_string()))?)
    }

    fn list_children(&self, parent_doc_id: Option<&str>) -> Result<Vec<Document>, StoreError> {
        let conn = self.conn();
        let sql = match parent_doc_id {
            Some(_) => "SELECT * FROM knowledge_documents WHERE parent_doc_id = ?1 ORDER BY modified DESC",
            None => "SELECT * FROM knowledge_documents WHERE parent_doc_id IS NULL ORDER BY modified DESC",
        };
        let mut stmt = conn.prepare(sql).map_err(|e| StoreError::Db(e.to_string()))?;
        // None（列根文档）的 SQL 无占位符，不能绑定参数；Some 才绑定 ?1
        let rows = if parent_doc_id.is_some() {
            stmt.query_map(params![parent_doc_id], row_to_doc)
        } else {
            stmt.query_map([], row_to_doc)
        }
        .map_err(|e| StoreError::Db(e.to_string()))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| StoreError::Db(e.to_string()))?);
        }
        Ok(out)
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
        self.emit(StoreEvent::DocumentUpdated { doc_id: doc_id.to_string() });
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
            let descendants = Self::collect_doc_descendants(&conn, doc_id)?;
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
        self.emit(StoreEvent::DocumentUpdated { doc_id: doc_id.to_string() });
        Ok(())
    }

    fn delete_document(&self, doc_id: &str) -> Result<(), StoreError> {
        let conn = self.conn();
        // 级联删：root 自身 + 所有子孙文档（collect_doc_descendants 不含 root，需手动补上）
        let mut to_delete = Self::collect_doc_descendants(&conn, doc_id)?;
        to_delete.push(doc_id.to_string());
        for id in &to_delete {
            conn.execute("DELETE FROM knowledge_documents WHERE doc_id = ?1", params![id])
                .map_err(|e| StoreError::Db(e.to_string()))?;
            conn.execute("DELETE FROM knowledge_blocks WHERE doc_id = ?1", params![id])
                .map_err(|e| StoreError::Db(e.to_string()))?;
            // 同步清 FTS + 派生索引，避免孤儿索引命中已删除的块
            conn.execute("DELETE FROM knowledge_blocks_fts WHERE doc_id = ?1", params![id])
                .map_err(|e| StoreError::Db(e.to_string()))?;
            conn.execute("DELETE FROM block_tree_index WHERE doc_id = ?1", params![id])
                .map_err(|e| StoreError::Db(e.to_string()))?;
        }
        self.emit(StoreEvent::DocumentDeleted { doc_id: doc_id.to_string() });
        Ok(())
    }

    fn mount_file(&self, doc_id: &str, file_id: &str) -> Result<(), StoreError> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare("SELECT file_ids FROM knowledge_documents WHERE doc_id = ?1")
            .map_err(|e| StoreError::Db(e.to_string()))?;
        let file_ids_str: String = stmt
            .query_row(params![doc_id], |row| row.get(0))
            .map_err(|_| StoreError::DocumentNotFound(doc_id.into()))?;
        let mut file_ids: Vec<String> = serde_json::from_str(&file_ids_str).unwrap_or_default();
        if !file_ids.contains(&file_id.to_string()) {
            file_ids.push(file_id.to_string());
            let new_json = serde_json::to_string(&file_ids).unwrap_or_else(|_| "[]".into());
            conn.execute(
                "UPDATE knowledge_documents SET file_ids = ?2 WHERE doc_id = ?1",
                params![doc_id, new_json],
            )
            .map_err(|e| StoreError::Db(e.to_string()))?;
        }
        self.emit(StoreEvent::DocumentUpdated { doc_id: doc_id.to_string() });
        Ok(())
    }

    fn unmount_file(&self, doc_id: &str, file_id: &str) -> Result<(), StoreError> {
        let conn = self.conn();
        let mut stmt = conn
            .prepare("SELECT file_ids FROM knowledge_documents WHERE doc_id = ?1")
            .map_err(|e| StoreError::Db(e.to_string()))?;
        let file_ids_str: String = stmt
            .query_row(params![doc_id], |row| row.get(0))
            .map_err(|_| StoreError::DocumentNotFound(doc_id.into()))?;
        let mut file_ids: Vec<String> = serde_json::from_str(&file_ids_str).unwrap_or_default();
        file_ids.retain(|f| f != file_id);
        let new_json = serde_json::to_string(&file_ids).unwrap_or_else(|_| "[]".into());
        conn.execute(
            "UPDATE knowledge_documents SET file_ids = ?2 WHERE doc_id = ?1",
            params![doc_id, new_json],
        )
        .map_err(|e| StoreError::Db(e.to_string()))?;
        self.emit(StoreEvent::DocumentUpdated { doc_id: doc_id.to_string() });
        Ok(())
    }
}

impl SqliteStore {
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
                .map_err(|e| StoreError::Db(e.to_string()))?
                .filter_map(|r| r.ok())
                .collect();
            for c in children {
                // 仅未访问过的子节点入栈（环在遍历层就被截断）
                if visited.insert(c.clone()) {
                    stack.push(c);
                }
            }
        }
        Ok(all)
    }

    /// 原子替换整个文档的块：单事务内删除旧块 + 写入新块 + 只重建一次索引。
    /// 供 Markdown 编辑器保存（save_edit 全量重写）使用——避免逐块 autocommit
    /// 的 O(n²) 索引重建，且中途失败自动回滚（不丢块）。
    pub fn replace_doc_blocks(
        &self,
        doc_id: &str,
        blocks: &[Block],
    ) -> Result<(), StoreError> {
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
            let sort = Self::compute_position(&*tx, &b.doc_id, None, None)?;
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
        Self::rebuild_tree_index_impl(&*tx, doc_id)?;
        tx.commit()
            .map_err(|e| StoreError::Db(format!("replace_doc_blocks commit: {e}")))?;
        // 整文档替换：发一条 block 级变更（block_id 空），前端 refetch 整文档
        self.emit(StoreEvent::BlockUpdated { doc_id: doc_id.to_string(), block_id: String::new() });
        Ok(())
    }
}

// ─── Block → SQL row ─────────────────────────────────────────────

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

fn row_to_block(row: &rusqlite::Row) -> rusqlite::Result<Block> {
    let properties_str: String = row.get("properties")?;
    let bt_str: String = row.get("block_type")?;
    Ok(Block {
        block_id: row.get("block_id")?,
        doc_id: row.get("doc_id")?,
        block_type: serde_json::from_str(&format!("\"{}\"", bt_str)).unwrap_or(BlockType::Paragraph),
        content: row.get("content")?,
        properties: serde_json::from_str(&properties_str).unwrap_or_default(),
        ref_id: row.get("ref_id")?,
        indent: row.get::<_, i64>("indent")?.max(0) as u32,
        created: row.get("created")?,
        modified: row.get("modified")?,
        author: row.get("author")?,
    })
}

// ─── BlockStore ─────────────────────────────────────────────────

impl BlockStore for SqliteStore {
    fn create_block(&self, block: &Block) -> Result<(), StoreError> {
        let conn = self.conn();
        // 平铺：默认 append 到文档末尾（调用方可随后 move_block 重排）
        let sort = Self::compute_position(&conn, &block.doc_id, None, None)?;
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
        self.rebuild_tree_index(&conn, &block.doc_id)?;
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
        Ok(rows.next().transpose().map_err(|e| StoreError::Db(e.to_string()))?)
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
            // 同步 FTS 索引（先删后插，FTS5 无 UPSERT）
            conn.execute(
                "DELETE FROM knowledge_blocks_fts WHERE block_id = ?1",
                params![block_id],
            ).map_err(|e| StoreError::Db(e.to_string()))?;
            // 只有文本类块才重建索引
            let bt_str: String = conn
                .query_row(
                    "SELECT block_type FROM knowledge_blocks WHERE doc_id = ?1 AND block_id = ?2",
                    params![doc_id, block_id],
                    |row| row.get(0),
                )
                .map_err(|e| StoreError::Db(e.to_string()))?;
            let bt: BlockType = serde_json::from_str(&format!("\"{}\"", bt_str))
                .unwrap_or(BlockType::Paragraph);
            if Self::is_indexable(&bt) {
                conn.execute(
                    "INSERT INTO knowledge_blocks_fts (block_id, doc_id, content) VALUES (?1, ?2, ?3)",
                    params![block_id, doc_id, c],
                ).map_err(|e| StoreError::Db(e.to_string()))?;
            }
        }
        if let Some(props) = properties {
            let json = serde_json::to_string(props).map_err(|e| StoreError::Loro(e.to_string()))?;
            conn.execute(
                "UPDATE knowledge_blocks SET properties = ?3, modified = ?4 WHERE doc_id = ?1 AND block_id = ?2",
                params![doc_id, block_id, json, now],
            ).map_err(|e| StoreError::Db(e.to_string()))?;
        }
        // type/content/properties 变化都可能影响树结构（标题区间/列表嵌套/hpath）→ 重建
        self.rebuild_tree_index(&conn, doc_id)?;
        self.emit(StoreEvent::BlockUpdated { doc_id: doc_id.to_string(), block_id: block_id.to_string() });
        Ok(())
    }

    fn update_block_type(
        &self, doc_id: &str, block_id: &str, block_type: BlockType,
    ) -> Result<(), StoreError> {
        let conn = self.conn();
        // 查旧类型：决定 FTS 行维护方向（可索引类型 ↔ 不可索引类型转换时增删）
        let old_type: Option<String> = conn
            .query_row(
                "SELECT block_type FROM knowledge_blocks WHERE doc_id = ?1 AND block_id = ?2",
                params![doc_id, block_id],
                |row| row.get::<_, String>(0),
            )
            .map_err(|e| StoreError::Db(e.to_string()))
            .ok();
        let now = now_epoch_millis();
        conn.execute(
            "UPDATE knowledge_blocks SET block_type = ?3, modified = ?4 WHERE doc_id = ?1 AND block_id = ?2",
            params![doc_id, block_id, block_type.as_str(), now],
        ).map_err(|e| StoreError::Db(e.to_string()))?;
        // FTS 同步：类型进出全文索引时增删行，避免残留旧索引 / 转换后不可搜
        let old_bt: BlockType = old_type
            .as_deref()
            .and_then(|s| serde_json::from_str(&format!("\"{s}\"")).ok())
            .unwrap_or(BlockType::Paragraph);
        match (Self::is_indexable(&old_bt), Self::is_indexable(&block_type)) {
            // 可索引 → 不可索引：删残留索引行
            (true, false) => {
                conn.execute(
                    "DELETE FROM knowledge_blocks_fts WHERE block_id = ?1",
                    params![block_id],
                )
                .map_err(|e| StoreError::Db(e.to_string()))?;
            }
            // 不可索引 → 可索引：补索引行
            (false, true) => {
                let content: Option<String> = conn
                    .query_row(
                        "SELECT content FROM knowledge_blocks WHERE doc_id = ?1 AND block_id = ?2",
                        params![doc_id, block_id],
                        |row| row.get(0),
                    )
                    .map_err(|e| StoreError::Db(e.to_string()))?;
                conn.execute(
                    "INSERT INTO knowledge_blocks_fts (block_id, doc_id, content) VALUES (?1, ?2, ?3)",
                    params![block_id, doc_id, content.unwrap_or_default()],
                )
                .map_err(|e| StoreError::Db(e.to_string()))?;
            }
            _ => {} // 同为可索引/不可索引：内容未变，无需维护
        }
        self.rebuild_tree_index(&conn, doc_id)?;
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
        // 同步 FTS 索引（高频内容保存路径）
        conn.execute(
            "DELETE FROM knowledge_blocks_fts WHERE block_id = ?1",
            params![block_id],
        ).map_err(|e| StoreError::Db(e.to_string()))?;
        let bt_str: String = conn
            .query_row(
                "SELECT block_type FROM knowledge_blocks WHERE doc_id = ?1 AND block_id = ?2",
                params![doc_id, block_id],
                |row| row.get(0),
            )
            .map_err(|e| StoreError::Db(e.to_string()))?;
        let bt: BlockType = serde_json::from_str(&format!("\"{}\"", bt_str))
            .unwrap_or(BlockType::Paragraph);
        if Self::is_indexable(&bt) {
            conn.execute(
                "INSERT INTO knowledge_blocks_fts (block_id, doc_id, content) VALUES (?1, ?2, ?3)",
                params![block_id, doc_id, content],
            ).map_err(|e| StoreError::Db(e.to_string()))?;
        }
        // 内容变化 → hpath 可能变 → 重建派生索引
        self.rebuild_tree_index(&conn, doc_id)?;
        self.emit(StoreEvent::BlockUpdated { doc_id: doc_id.to_string(), block_id: block_id.to_string() });
        Ok(())
    }

    fn update_block_properties(
        &self, doc_id: &str, block_id: &str, props: &BlockProperties,
    ) -> Result<(), StoreError> {
        let conn = self.conn();
        let now = now_epoch_millis();
        let json = serde_json::to_string(props).map_err(|e| StoreError::Loro(e.to_string()))?;
        conn.execute(
            "UPDATE knowledge_blocks SET properties = ?3, modified = ?4 WHERE doc_id = ?1 AND block_id = ?2",
            params![doc_id, block_id, json, now],
        ).map_err(|e| StoreError::Db(e.to_string()))?;
        // heading level 在 properties → 树结构可能变 → 重建
        self.rebuild_tree_index(&conn, doc_id)?;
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
        let new_sort = Self::compute_position(&conn, doc_id, after, before)?;
        conn.execute(
            "UPDATE knowledge_blocks SET sort = ?3, modified = ?4 WHERE doc_id = ?1 AND block_id = ?2",
            params![doc_id, block_id, new_sort, now],
        ).map_err(|e| StoreError::Db(e.to_string()))?;
        self.rebuild_tree_index(&conn, doc_id)?;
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
        self.rebuild_tree_index(&conn, doc_id)?;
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
        self.rebuild_tree_index(&conn, doc_id)?;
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

// ─── 时间戳 ──────────────────────────────────────────────────────

fn now_epoch_millis() -> String {
    format!(
        "{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    )
}

// ─── 单元测试 ────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge::model::{BlockProperties, BlockType, Document};
    use crate::repo::init_memory_db;

    fn mid(lo: &str, hi: &str) -> String {
        SqliteStore::mid_position(lo, Some(hi))
    }

    fn doc(id: &str) -> Document {
        Document {
            doc_id: id.to_string(),
            title: id.to_string(),
            icon: None,
            file_ids: Vec::new(),
            tags: Vec::new(),
            parent_doc_id: None,
            created: "0".into(),
            modified: "0".into(),
            author: "test".into(),
            permission: None,
        }
    }

    fn block(id: &str, content: &str) -> Block {
        Block {
            block_id: id.to_string(),
            block_type: BlockType::Paragraph,
            properties: BlockProperties::new(),
            content: Some(content.to_string()),
            ref_id: None,
            indent: 0,
            doc_id: "d1".into(),
            created: "0".into(),
            modified: "0".into(),
            author: "test".into(),
        }
    }

    /// mid_position 必须产出严格落在 (lo, hi) 之间的值
    #[test]
    fn mid_position_strictly_between() {
        // 一般情况：取共享前缀后首字节中点
        let m = mid("a", "c");
        assert!(m.as_str() > "a" && m.as_str() < "c", "{m}");
        // lo 是 hi 的前缀（#1 修复的核心：insert-before-first-block）
        let m = mid("a", "a0");
        assert!(m.as_str() > "a" && m.as_str() < "a0", "mid(\"a\",\"a0\")={m} 应在两者之间");
        // 前缀 + 长后缀
        let m = mid("a0", "a0n");
        assert!(m.as_str() > "a0" && m.as_str() < "a0n", "mid(\"a0\",\"a0n\")={m}");
        // 首字节相邻（递归 grow）
        let m = mid("a0", "a1");
        assert!(m.as_str() > "a0" && m.as_str() < "a1", "mid(\"a0\",\"a1\")={m}");
        // 相邻 + 尾部（此前会产出 < lo 的值）
        let m = mid("a0z", "a1a");
        assert!(m.as_str() > "a0z" && m.as_str() < "a1a", "mid(\"a0z\",\"a1a\")={m}");
    }

    /// 连续中点插入保持线性序（模拟 create_block + move_block 反复插入）
    #[test]
    fn mid_position_chain_stays_sorted() {
        let mut seq: Vec<String> = vec!["a0".to_string()];
        // 反复在首元素前插入（lo 默认 "a"）
        for _ in 0..20 {
            let m = SqliteStore::mid_position("a", seq.first().map(String::as_str));
            seq.insert(0, m);
        }
        // 反复在末尾后插入
        for _ in 0..20 {
            let m = SqliteStore::mid_position(seq.last().map(String::as_str).unwrap(), None);
            seq.push(m);
        }
        let mut sorted = seq.clone();
        sorted.sort();
        assert_eq!(seq, sorted, "连续中点插入后应保持线性序");
    }

    /// replace_doc_blocks 原子替换：含空块、二次替换、ID 保持
    #[test]
    fn replace_doc_blocks_swaps_whole_doc() {
        let store = SqliteStore::new(init_memory_db());
        store.create_document(&doc("d1")).unwrap();

        store
            .replace_doc_blocks("d1", &[block("b1", "段落一"), block("b2", ""), block("b3", "段落二")])
            .unwrap();
        let got = store.list_blocks("d1").unwrap();
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].block_id, "b1");
        assert_eq!(got[1].content.as_deref(), Some(""), "空块（空行）应保留");
        assert_eq!(got[2].block_id, "b3");

        // 二次替换：旧块全清，新块就位
        store.replace_doc_blocks("d1", &[block("b4", "新")]).unwrap();
        let got = store.list_blocks("d1").unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].block_id, "b4");
        assert_eq!(got[0].content.as_deref(), Some("新"));
    }

    /// list_children(None) 列根文档（#7 修复：None 分支 SQL 无占位符）
    #[test]
    fn list_children_none_lists_roots() {
        let store = SqliteStore::new(init_memory_db());
        store.create_document(&doc("root")).unwrap();
        let roots = store.list_children(None).unwrap();
        assert_eq!(roots.len(), 1, "根文档应能列出");
        assert_eq!(roots[0].doc_id, "root");
    }

    /// move_document 防环（#13/#6 修复）
    #[test]
    fn move_document_rejects_cycle() {
        let store = SqliteStore::new(init_memory_db());
        let a = doc("a");
        let mut b = doc("b");
        b.parent_doc_id = Some("a".into());
        store.create_document(&a).unwrap();
        store.create_document(&b).unwrap();
        // 把 a 移到自己的子孙 b 下 → 成环，应拒绝
        let err = store.move_document("a", Some("b"));
        assert!(err.is_err(), "移动到子孙下应被拒绝");
        // 把 b 移到不存在的父 → ParentNotFound
        let err = store.move_document("b", Some("ghost"));
        assert!(matches!(err, Err(StoreError::ParentNotFound(_))));
    }
}
