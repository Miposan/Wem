//! 索引库：把索引行存进 SQLite，按篇替换。
//!
//! 写只有一个入口：按篇替换。先删这篇的旧行，再插新行，一个事务，中途失败时旧行保留。
//! 读回答四个问题：哪篇文档在哪个文件里，一个块属于哪篇，谁引用了某个目标，
//! 哪些块的正文里出现过某个词。
//!
//! 索引可能比工作空间晚一步，但不能错一步。读的一方拿不准时以包为准，错了就重建。
//! 同一个路径只能对应一篇文档：文件被另一篇顶替后，原来那一篇的行要让位。

use std::path::Path;
use std::sync::{Arc, Mutex};

use rusqlite::{Connection, OptionalExtension, params};
use wem_db::{Db, DbInitError, lock_db};

use super::rows::{DocRows, RefKind};
use super::schema;

// ─── 错误 ────────────────────────────────────────────────────────

/// 索引库操作失败。
#[derive(Debug, thiserror::Error)]
#[error("索引库操作失败: {0}")]
pub struct IndexError(#[source] rusqlite::Error);

impl From<rusqlite::Error> for IndexError {
    fn from(source: rusqlite::Error) -> Self {
        Self(source)
    }
}

// ─── 读出来的形状 ────────────────────────────────────────────────

/// 磁盘上一个文件的事实。扫描工作空间时和索引里记的比，都没变就不用打开包。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileFacts {
    pub mtime_ms: i64,
    pub size: u64,
}

/// 索引里记着的一篇文档。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocEntry {
    pub doc_id: String,
    pub path: String,
    pub title: String,
    pub entry_hash: String,
    pub mtime_ms: i64,
    pub size: u64,
}

/// 一条反链：引用方的块，和它所在的文档。body 是引用方那一块的正文，界面直接拿它显示
/// 并把引用处标出来；引用方不是文本块时（比如一个 embed 块）是空串。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backlink {
    pub block_id: String,
    pub doc_id: String,
    pub doc_title: String,
    pub body: String,
}

/// 一条全文检索的命中：哪个块、在哪篇文档里、正文是什么。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub block_id: String,
    pub doc_id: String,
    pub body: String,
}

// ─── 索引库 ──────────────────────────────────────────────────────

/// 一次搜索最多回这么多条。再多也没有人往下翻，要更少就把词写具体。
const SEARCH_LIMIT: u32 = 200;

const DOC_COLUMNS: &str = "doc_id, path, title, entry_hash, mtime_ms, size";

/// 再开一份得到的是同一个数据库连接的另一个句柄，读写仍然在同一个连接上排队。
#[derive(Clone)]
pub struct IndexStore {
    db: Db,
}

impl IndexStore {
    /// 打开一个索引库文件。表不在这里就建，表结构的版本对不上就清空。
    /// 每个工作空间一份，放在它自己的 .wem 里。
    pub fn open_file(path: &Path) -> Result<Self, DbInitError> {
        let path = path.to_str().ok_or_else(|| {
            DbInitError::CreateDir(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "路径不是合法的 UTF-8",
            ))
        })?;
        let conn = wem_db::open(path)?;
        let db: Db = Arc::new(Mutex::new(conn));
        schema::ensure(&lock_db(&db))?;
        Ok(Self { db })
    }

    /// 内存里的索引库。只有测试用。
    #[cfg(test)]
    pub(crate) fn open_memory() -> Self {
        let db = wem_db::open_memory_db();
        // 内存库和写死的建表语句，建不出来只可能是 sqlite 自己出了问题，没有退路
        schema::ensure(&lock_db(&db)).expect("在内存库里建索引表");
        Self { db }
    }

    // ─── 写 ──────────────────────────────────────────────────────

    /// 按篇替换索引行，同时记下它在哪个文件里。
    pub fn replace(&self, doc: &DocRows, path: &str, file: FileFacts) -> Result<(), IndexError> {
        let mut conn = lock_db(&self.db);
        let tx = conn.transaction()?;
        // 这个路径上原来是别的文档：文件被顶替了，那一篇的行一并让位
        let displaced: Option<String> = tx
            .query_row(
                "SELECT doc_id FROM index_docs WHERE path = ?1 AND doc_id <> ?2",
                params![path, doc.doc_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(other) = displaced.as_deref() {
            delete_doc(&tx, other)?;
        }
        delete_doc(&tx, &doc.doc_id)?;

        tx.execute(
            "INSERT INTO index_docs (doc_id, path, title, entry_hash, mtime_ms, size)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                doc.doc_id,
                path,
                doc.title,
                doc.content_hash,
                file.mtime_ms,
                file.size,
            ],
        )?;
        for block in &doc.blocks {
            tx.execute(
                "INSERT INTO index_blocks (block_id, doc_id, parent_id, df, depth, block_type, props)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    block.block_id,
                    doc.doc_id,
                    block.parent_id,
                    block.df,
                    block.depth,
                    block.block_type,
                    block.props,
                ],
            )?;
        }
        for reference in &doc.refs {
            tx.execute(
                "INSERT INTO index_refs (target_id, kind, from_block, doc_id)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    reference.target,
                    reference.kind.as_str(),
                    reference.from,
                    doc.doc_id
                ],
            )?;
        }
        for entry in &doc.search {
            tx.execute(
                "INSERT INTO index_fts (block_id, doc_id, body) VALUES (?1, ?2, ?3)",
                params![entry.block_id, doc.doc_id, entry.body],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// 文件换了路径，或者只是在原来的路径上重新存了一次，索引行不用变：
    /// 只更新路径、时间和大小。下一次扫描看到事实一致，就不会再打开它。
    pub fn relocate(&self, doc_id: &str, path: &str, file: FileFacts) -> Result<(), IndexError> {
        let conn = lock_db(&self.db);
        conn.execute(
            "UPDATE index_docs SET path = ?2, mtime_ms = ?3, size = ?4 WHERE doc_id = ?1",
            params![doc_id, path, file.mtime_ms, file.size],
        )?;
        Ok(())
    }

    /// 一篇文档从工作空间里消失了，删掉它的全部行。
    pub fn remove(&self, doc_id: &str) -> Result<(), IndexError> {
        let mut conn = lock_db(&self.db);
        let tx = conn.transaction()?;
        delete_doc(&tx, doc_id)?;
        tx.commit()?;
        Ok(())
    }

    /// 清空全部索引行。下一次扫描工作空间会把它重新算出来。
    pub fn clear(&self) -> Result<(), IndexError> {
        schema::clear(&lock_db(&self.db))?;
        Ok(())
    }

    // ─── 读 ──────────────────────────────────────────────────────

    pub fn doc_by_path(&self, path: &str) -> Result<Option<DocEntry>, IndexError> {
        let conn = lock_db(&self.db);
        Ok(conn
            .query_row(
                &format!("SELECT {DOC_COLUMNS} FROM index_docs WHERE path = ?1"),
                [path],
                doc_info,
            )
            .optional()?)
    }

    pub fn doc_of_block(&self, block_id: &str) -> Result<Option<String>, IndexError> {
        let conn = lock_db(&self.db);
        Ok(conn
            .query_row(
                "SELECT doc_id FROM index_blocks WHERE block_id = ?1",
                [block_id],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// 按文档 ID 找它在哪个文件里。文件改名或移动之后，靠它认出这是原来那一篇。
    pub fn doc_by_id(&self, doc_id: &str) -> Result<Option<DocEntry>, IndexError> {
        let conn = lock_db(&self.db);
        Ok(conn
            .query_row(
                &format!("SELECT {DOC_COLUMNS} FROM index_docs WHERE doc_id = ?1"),
                [doc_id],
                doc_info,
            )
            .optional()?)
    }

    /// 工作空间里的全部文档，按路径排。
    pub fn docs(&self) -> Result<Vec<DocEntry>, IndexError> {
        let conn = lock_db(&self.db);
        let mut stmt = conn.prepare(&format!(
            "SELECT {DOC_COLUMNS} FROM index_docs ORDER BY path"
        ))?;
        let rows = stmt.query_map([], doc_info)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// 谁引用了某个目标，连引用方那一块的正文和所在文档的标题一起交回。
    ///
    /// 给的是文档，指向它本身的引用和指向它任意一个块的引用都交回。同一个块里引用了
    /// 多次只算一条。正文只在全文表里有，引用方不是文本块时是空串。
    pub fn refs_to(&self, target: &str, kind: RefKind) -> Result<Vec<Backlink>, IndexError> {
        let conn = lock_db(&self.db);
        let mut stmt = conn.prepare(&format!(
            "{BACKLINK_COLUMNS} WHERE {filter} ORDER BY r.rowid",
            filter = match kind {
                RefKind::Doc => "(r.kind = 'doc' AND r.target_id = ?1)
                     OR (r.kind = 'block' AND r.target_id IN
                         (SELECT block_id FROM index_blocks WHERE doc_id = ?1))"
                    .to_string(),
                RefKind::Block | RefKind::Asset => {
                    format!("r.target_id = ?1 AND r.kind = '{}'", kind.as_str())
                }
            }
        ))?;
        let rows = stmt.query_map([target], |row| {
            Ok(Backlink {
                block_id: row.get(0)?,
                doc_id: row.get(1)?,
                doc_title: row.get(2)?,
                body: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
            })
        })?;
        let mut seen = std::collections::BTreeSet::new();
        let mut backlinks = Vec::new();
        for row in rows {
            let row = row?;
            if seen.insert(row.block_id.clone()) {
                backlinks.push(row);
            }
        }
        Ok(backlinks)
    }

    /// 哪些块的正文里出现过某个词。
    ///
    /// 分词器不会切开连续的汉字，所以两条路一起走：按词匹配管西文，子串匹配管汉字。
    /// 两条路的结果合并去重。doc 给了就只搜那一篇。limit 超过上限的按上限算。
    pub fn search(
        &self,
        query: &str,
        doc: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SearchHit>, IndexError> {
        let needle = query.trim();
        if needle.is_empty() {
            return Ok(Vec::new());
        }
        let conn = lock_db(&self.db);
        let mut stmt = conn.prepare(
            "SELECT block_id, doc_id, body FROM index_fts WHERE index_fts MATCH ?1
                 AND (?2 IS NULL OR doc_id = ?2)
             UNION
             SELECT block_id, doc_id, body FROM index_fts WHERE instr(body, ?3) > 0
                 AND (?2 IS NULL OR doc_id = ?2)
             ORDER BY doc_id, block_id
             LIMIT ?4",
        )?;
        // 整个输入当成一个带引号的前缀查询，输入里的引号按全文索引的写法加倍，不会被当成语法
        let phrase = format!("\"{}\"*", needle.replace('"', "\"\""));
        let limit = limit.clamp(1, SEARCH_LIMIT as usize) as u32;
        let rows = stmt.query_map(params![phrase, doc, needle, limit], |row| {
            Ok(SearchHit {
                block_id: row.get(0)?,
                doc_id: row.get(1)?,
                body: row.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }
}

/// 反链的列：引用方、它所在的文档和标题，还有它的正文（全文表里没有就是 NULL，读成空串）。
const BACKLINK_COLUMNS: &str = "SELECT r.from_block, r.doc_id, d.title,
        (SELECT f.body FROM index_fts AS f WHERE f.block_id = r.from_block)
    FROM index_refs AS r
    JOIN index_docs AS d ON d.doc_id = r.doc_id";

/// 删掉一篇文档的全部行。
fn delete_doc(conn: &Connection, doc_id: &str) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM index_fts WHERE doc_id = ?1", [doc_id])?;
    conn.execute("DELETE FROM index_refs WHERE doc_id = ?1", [doc_id])?;
    conn.execute("DELETE FROM index_blocks WHERE doc_id = ?1", [doc_id])?;
    conn.execute("DELETE FROM index_docs WHERE doc_id = ?1", [doc_id])?;
    Ok(())
}

fn doc_info(row: &rusqlite::Row<'_>) -> rusqlite::Result<DocEntry> {
    Ok(DocEntry {
        doc_id: row.get(0)?,
        path: row.get(1)?,
        title: row.get(2)?,
        entry_hash: row.get(3)?,
        mtime_ms: row.get(4)?,
        size: row.get(5)?,
    })
}

#[cfg(test)]
mod tests {
    use super::super::rows::{BlockRow, RefRow, SearchRow};
    use super::*;

    const FILE: FileFacts = FileFacts {
        mtime_ms: 1_000,
        size: 42,
    };

    fn open() -> IndexStore {
        IndexStore::open_memory()
    }

    /// 一篇文档的索引行：一个标题块、一个段落块；段落指向 target；段落的正文进全文检索。
    /// suffix 用来造出另一组块，模拟同一篇文档改过之后的样子。
    fn rows(doc_id: &str, title: &str, suffix: &str) -> DocRows {
        let body = format!("工具系统的 design 笔记 {suffix}");
        DocRows {
            doc_id: doc_id.to_string(),
            title: title.to_string(),
            content_hash: suffix.repeat(32),
            blocks: vec![
                BlockRow {
                    block_id: format!("{doc_id}-h{suffix}"),
                    parent_id: None,
                    df: 0,
                    depth: 0,
                    block_type: "heading".to_string(),
                    props: "{}".to_string(),
                },
                BlockRow {
                    block_id: format!("{doc_id}-p{suffix}"),
                    parent_id: None,
                    df: 1,
                    depth: 0,
                    block_type: "paragraph".to_string(),
                    props: "{}".to_string(),
                },
            ],
            refs: vec![RefRow {
                target: "target".to_string(),
                kind: RefKind::Doc,
                from: format!("{doc_id}-p{suffix}"),
            }],
            search: vec![SearchRow {
                block_id: format!("{doc_id}-p{suffix}"),
                body,
            }],
        }
    }

    #[test]
    fn rows_come_back_as_they_were_written() {
        let store = open();
        let doc = rows("a", "甲", "1");
        store.replace(&doc, "notes/a.wemd", FILE).unwrap();

        assert_eq!(
            store.doc_by_path("notes/a.wemd").unwrap(),
            Some(DocEntry {
                doc_id: "a".to_string(),
                path: "notes/a.wemd".to_string(),
                title: "甲".to_string(),
                entry_hash: "1".repeat(32),
                mtime_ms: 1_000,
                size: 42,
            })
        );
        assert_eq!(store.docs().unwrap().len(), 1);
        assert_eq!(store.doc_of_block("a-p1").unwrap().as_deref(), Some("a"));
        assert_eq!(
            store.refs_to("target", RefKind::Doc).unwrap(),
            vec![Backlink {
                block_id: "a-p1".to_string(),
                doc_id: "a".to_string(),
                doc_title: "甲".to_string(),
                body: "工具系统的 design 笔记 1".to_string(),
            }]
        );
        assert_eq!(store.doc_by_id("a").unwrap().unwrap().path, "notes/a.wemd");
        assert_eq!(store.doc_by_id("没有这篇").unwrap(), None);
        for word in ["工具", "Design", "笔记", "design 笔记"] {
            let hits = store.search(word, None, 50).unwrap();
            assert_eq!(
                hits,
                vec![SearchHit {
                    block_id: "a-p1".to_string(),
                    doc_id: "a".to_string(),
                    body: "工具系统的 design 笔记 1".to_string(),
                }],
                "搜「{word}」应命中那一段"
            );
        }
        assert!(
            store.search("   ", None, 50).unwrap().is_empty(),
            "空的搜索词不查"
        );
        assert!(store.search("没有这个词", None, 50).unwrap().is_empty());

        store
            .replace(&rows("b", "乙", "2"), "notes/b.wemd", FILE)
            .unwrap();
        let hits = store.search("工具", Some("b"), 50).unwrap();
        assert_eq!(hits.len(), 1, "可以只搜一篇");
        assert_eq!(hits[0].doc_id, "b");
        assert_eq!(
            store.search("工具", None, 1).unwrap().len(),
            1,
            "条数有上限"
        );
        assert_eq!(
            store.search("工具", None, 0).unwrap().len(),
            1,
            "上限给 0 也按一条算"
        );
        assert_eq!(
            store.search("工具", None, 50).unwrap().len(),
            2,
            "两篇都命中"
        );
    }

    /// 全文表的 block_id 和 doc_id 不参与索引：搜一个块的 ID 不该命中它
    #[test]
    fn block_and_doc_ids_are_not_searchable() {
        let store = open();
        store
            .replace(&rows("a", "甲", "1"), "a.wemd", FILE)
            .unwrap();
        assert!(
            store.search("a-p1", None, 50).unwrap().is_empty(),
            "块的 ID"
        );
        assert!(
            store.search("p1", None, 50).unwrap().is_empty(),
            "ID 的一段"
        );
        assert!(store.search("a", None, 50).unwrap().is_empty(), "文档的 ID");
        assert_eq!(
            store.search("工具", None, 50).unwrap().len(),
            1,
            "正文照常能搜到"
        );
    }

    /// 按文档查反链：指向文档本身的和指向它的块的都交回，同一个块只算一条
    #[test]
    fn backlinks_to_a_document_cover_its_blocks_and_dedupe() {
        let store = open();
        let mut a = rows("a", "甲", "1");
        a.refs = vec![
            RefRow {
                target: "a".into(),
                kind: RefKind::Doc,
                from: "a-p1".into(),
            },
            RefRow {
                target: "a-h1".into(),
                kind: RefKind::Block,
                from: "a-p1".into(),
            },
        ];
        let mut b = rows("b", "乙", "2");
        b.refs = vec![RefRow {
            target: "a-h1".into(),
            kind: RefKind::Block,
            from: "b-p1".into(),
        }];
        store.replace(&a, "a.wemd", FILE).unwrap();
        store.replace(&b, "b.wemd", FILE).unwrap();
        let links = store.refs_to("a", RefKind::Doc).unwrap();
        let ids: Vec<&str> = links.iter().map(|link| link.block_id.as_str()).collect();
        assert_eq!(ids, ["a-p1", "b-p1"]);
        let titles: Vec<&str> = links.iter().map(|link| link.doc_title.as_str()).collect();
        assert_eq!(titles, ["甲", "乙"], "标题是引用方所在文档的标题");
        assert_eq!(store.refs_to("a-h1", RefKind::Block).unwrap().len(), 2);
        assert!(store.refs_to("nothing", RefKind::Doc).unwrap().is_empty());
    }

    #[test]
    fn replacing_a_doc_drops_its_old_rows() {
        let store = open();
        store
            .replace(&rows("a", "甲", "1"), "a.wemd", FILE)
            .unwrap();
        store
            .replace(&rows("a", "甲改", "2"), "a.wemd", FILE)
            .unwrap();
        assert_eq!(store.doc_of_block("a-p1").unwrap(), None, "旧的块不在了");
        assert_eq!(store.doc_of_block("a-p2").unwrap().as_deref(), Some("a"));
        assert_eq!(store.docs().unwrap()[0].title, "甲改");
        assert_eq!(
            store.refs_to("target", RefKind::Doc).unwrap().len(),
            1,
            "引用不重复"
        );
    }

    #[test]
    fn a_doc_can_be_removed_without_touching_its_neighbours() {
        let store = open();
        store
            .replace(&rows("a", "甲", "1"), "a.wemd", FILE)
            .unwrap();
        store
            .replace(&rows("b", "乙", "1"), "b.wemd", FILE)
            .unwrap();
        store.remove("a").unwrap();
        let left: Vec<String> = store
            .docs()
            .unwrap()
            .into_iter()
            .map(|doc| doc.doc_id)
            .collect();
        assert_eq!(left, vec!["b".to_string()]);
        assert_eq!(store.doc_of_block("b-p1").unwrap().as_deref(), Some("b"));
        assert!(
            store
                .search("工具", None, 50)
                .unwrap()
                .iter()
                .all(|hit| hit.doc_id == "b")
        );
    }

    #[test]
    fn a_moved_file_is_relocated_without_reindexing() {
        let store = open();
        store
            .replace(&rows("a", "甲", "1"), "a.wemd", FILE)
            .unwrap();
        store
            .relocate(
                "a",
                "归档/a.wemd",
                FileFacts {
                    mtime_ms: 2_000,
                    size: 42,
                },
            )
            .unwrap();
        assert_eq!(store.doc_by_path("a.wemd").unwrap(), None);
        let moved = store.doc_by_path("归档/a.wemd").unwrap().unwrap();
        assert_eq!(moved.mtime_ms, 2_000);
        assert_eq!(moved.entry_hash, "1".repeat(32), "内容没变，哈希不动");
        assert_eq!(store.doc_of_block("a-p1").unwrap().as_deref(), Some("a"));
    }

    #[test]
    fn one_path_holds_one_doc() {
        let store = open();
        store
            .replace(&rows("a", "甲", "1"), "a.wemd", FILE)
            .unwrap();
        store
            .replace(&rows("b", "乙", "1"), "a.wemd", FILE)
            .unwrap();
        assert_eq!(
            store.doc_of_block("a-p1").unwrap(),
            None,
            "被顶替的那一篇要让位"
        );
        let left: Vec<String> = store
            .docs()
            .unwrap()
            .into_iter()
            .map(|doc| doc.doc_id)
            .collect();
        assert_eq!(left, vec!["b".to_string()]);
    }

    #[test]
    fn an_older_schema_is_emptied_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("index.sqlite");
        {
            let store = IndexStore::open_file(&path).unwrap();
            store
                .replace(&rows("a", "甲", "1"), "a.wemd", FILE)
                .unwrap();
            lock_db(&store.db)
                .execute("UPDATE index_meta SET value = '0'", [])
                .unwrap();
        }
        let store = IndexStore::open_file(&path).unwrap();
        assert!(store.docs().unwrap().is_empty(), "旧结构的行应被清空");
    }
}
