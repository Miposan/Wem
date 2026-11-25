//! 旧库的一次性导入：把存在 SQLite 里的文档导出成文档包。
//!
//! 旧模型里块是平铺的，父子关系在派生索引 block_tree_index 里，按标题区间和列表
//! 缩进推出来。新模型里标题是叶子，不装子块，所以挂在标题下面的块导入之后提升一层，
//! 变成标题的兄弟。顺序照旧的排序键。
//!
//! 文件夹照文档树来：子文档放在以父文档命名的文件夹里。
//!
//! 只在升级的时候跑，可以重复跑：同一篇文档每次都写进同一个文件。
//! 有一篇不合规不挡住其它的，它被跳过并报出来，旧库原样留着。
//! 全部导出成功之后，调用方用 drop_legacy_tables 把旧表删掉。有一篇没导出去，旧表就得留着。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use rusqlite::Connection;
use wem_db::Db;
use wem_protocol::knowledge::BlockType;

use crate::naming::file_name;
use crate::rules;
use crate::wemd::{BlockNode, DocTree, EXTENSION, Package, PackageError, validate};

// ─── 结果与错误 ──────────────────────────────────────────────────

/// 一次导入的结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Import {
    /// 写出来的文件，相对工作空间根。
    pub documents: Vec<PathBuf>,
    /// 没导出去的文档，和原因。
    pub skipped: Vec<Skipped>,
}

/// 一篇没导出去的文档。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub doc_id: String,
    pub title: String,
    pub reason: String,
}

/// 导入失败。
#[derive(Debug, thiserror::Error)]
pub enum MigrateError {
    #[error("读旧库失败: {0}")]
    Legacy(#[from] rusqlite::Error),
    #[error("把 {path} 写成文档包失败: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: PackageError,
    },
}

// ─── 导入 ────────────────────────────────────────────────────────

/// 把旧库里的全部文档写成文档包，放进工作空间的文件夹。调用方之后扫一遍工作空间建索引。
pub fn import_legacy(db: &Db, root: &Path) -> Result<Import, MigrateError> {
    let mut import = Import::default();
    let conn = wem_db::lock_db(db);
    if !has_legacy_tables(&conn)? {
        return Ok(import);
    }
    let docs = legacy_documents(&conn)?;
    let placements = place_documents(&docs, root);

    for doc in &docs {
        let Some(placement) = placements.get(&doc.id) else {
            continue;
        };
        let path = placement.folder.join(&placement.file);
        let written = match legacy_tree(&conn, doc)? {
            Draft::Invalid(reason) => {
                import.skipped.push(Skipped {
                    doc_id: doc.id.clone(),
                    title: doc.title.clone(),
                    reason,
                });
                continue;
            }
            Draft::Ready(tree) => write_package(tree, root, &placement.folder, &path),
        };
        written?;
        import.documents.push(path);
    }
    Ok(import)
}

/// 旧库还在不在：库里还有旧表。在的话，启动时要先导出。
pub fn has_legacy(db: &Db) -> Result<bool, MigrateError> {
    has_legacy_tables(&wem_db::lock_db(db))
}

/// 旧库的四张表。索引跟着表一起删。
const LEGACY_TABLES: [&str; 4] = [
    "knowledge_blocks_fts",
    "block_tree_index",
    "knowledge_blocks",
    "knowledge_documents",
];

/// 删掉旧库的表。只在每一篇都导出成功之后调用：有一篇没导出去，旧表是它唯一的一份。
/// 重复调用没有副作用。
pub fn drop_legacy_tables(db: &Db) -> Result<(), MigrateError> {
    let conn = wem_db::lock_db(db);
    for table in LEGACY_TABLES {
        conn.execute(&format!("DROP TABLE IF EXISTS {table}"), [])?;
    }
    Ok(())
}

/// 写出一个包：先建文件夹，再存盘。两种磁盘错误报成同一种。
fn write_package(
    tree: DocTree,
    root: &Path,
    folder: &Path,
    path: &Path,
) -> Result<(), MigrateError> {
    let at = |source: PackageError| MigrateError::Write {
        path: path.to_path_buf(),
        source,
    };
    std::fs::create_dir_all(root.join(folder)).map_err(|error| at(PackageError::Io(error)))?;
    Package::new(tree).save(&root.join(path)).map_err(at)
}

/// 旧库里的一篇文档。
#[derive(Clone)]
struct LegacyDoc {
    id: String,
    title: String,
    parent: Option<String>,
}

/// 一篇文档被放到了哪里。
struct Placement {
    /// 相对工作空间根的文件夹。
    folder: PathBuf,
    /// 文件名，带扩展名。
    file: String,
}

fn has_legacy_tables(conn: &Connection) -> Result<bool, MigrateError> {
    let exists: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'knowledge_documents')
              AND EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'knowledge_blocks')",
        [],
        |row| row.get(0),
    )?;
    Ok(exists)
}

fn legacy_documents(conn: &Connection) -> Result<Vec<LegacyDoc>, MigrateError> {
    let mut stmt = conn
        .prepare("SELECT doc_id, title, parent_doc_id FROM knowledge_documents ORDER BY doc_id")?;
    let docs = stmt.query_map([], |row| {
        Ok(LegacyDoc {
            id: row.get(0)?,
            title: row.get(1)?,
            parent: row.get(2)?,
        })
    })?;
    let mut docs = docs.collect::<rusqlite::Result<Vec<_>>>()?;
    // 同名的时候，排在前面的拿到不加序号的名字。按标题排，再按 ID 排，结果只取决于旧库
    docs.sort_by(|a, b| a.title.cmp(&b.title).then(a.id.cmp(&b.id)));
    Ok(docs)
}

/// 给每篇文档定文件夹和文件名。父文档必须先放，才知道子文档的文件夹叫什么。
/// 父文档在旧库里找不到的，当根文档放；父链成环的，也当根文档放。
fn place_documents(docs: &[LegacyDoc], root: &Path) -> HashMap<String, Placement> {
    let known: HashSet<&str> = docs.iter().map(|doc| doc.id.as_str()).collect();
    let mut pending: Vec<LegacyDoc> = docs
        .iter()
        .map(|doc| LegacyDoc {
            parent: doc
                .parent
                .as_deref()
                .filter(|parent| known.contains(parent))
                .map(str::to_string),
            ..doc.clone()
        })
        .collect();
    let mut placements: HashMap<String, Placement> = HashMap::new();
    let mut taken: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();

    loop {
        let before = pending.len();
        let mut still = Vec::new();
        for doc in pending {
            if doc
                .parent
                .as_deref()
                .is_some_and(|parent| !placements.contains_key(parent))
            {
                still.push(doc);
                continue;
            }
            place_document(&doc, root, &mut placements, &mut taken);
        }
        if still.len() == before {
            // 这一轮一篇都没放下：剩下的父链成环了，当根文档放
            for mut doc in still {
                doc.parent = None;
                place_document(&doc, root, &mut placements, &mut taken);
            }
            break;
        }
        pending = still;
    }
    placements
}

/// 把一篇文档放进它的文件夹，记下它落在哪。
fn place_document(
    doc: &LegacyDoc,
    root: &Path,
    placements: &mut HashMap<String, Placement>,
    taken: &mut BTreeMap<PathBuf, BTreeSet<String>>,
) {
    let folder = match doc.parent.as_deref() {
        None => PathBuf::new(),
        Some(parent) => placements[parent].folder.join(placements[parent].stem()),
    };
    let file = file_name(
        root,
        &folder,
        &doc.title,
        &doc.id,
        taken.entry(folder.clone()).or_default(),
    );
    placements.insert(doc.id.clone(), Placement { folder, file });
}

impl Placement {
    /// 文件名去掉扩展名，子文档的文件夹就用它命名。
    fn stem(&self) -> String {
        self.file
            .strip_suffix(&format!(".{EXTENSION}"))
            .unwrap_or(&self.file)
            .to_string()
    }
}

// ─── 从平铺的块搭出树 ────────────────────────────────────────────

enum Draft {
    Ready(DocTree),
    Invalid(String),
}

struct LegacyBlock {
    id: String,
    kind: String,
    content: Option<String>,
    reference: Option<String>,
    properties: String,
    /// 旧索引推出来的父块。标题也可能出现在这里，它在新模型里装不了子块。
    parent: Option<String>,
}

fn legacy_tree(conn: &Connection, doc: &LegacyDoc) -> Result<Draft, MigrateError> {
    let mut stmt = conn.prepare(
        "SELECT b.block_id, b.block_type, b.content, b.ref_id, b.properties, t.parent_id
         FROM knowledge_blocks b
         LEFT JOIN block_tree_index t ON t.block_id = b.block_id AND t.doc_id = b.doc_id
         WHERE b.doc_id = ?1
         ORDER BY b.sort",
    )?;
    let blocks = stmt.query_map([doc.id.as_str()], |row| {
        Ok(LegacyBlock {
            id: row.get(0)?,
            kind: row.get(1)?,
            content: row.get(2)?,
            reference: row.get(3)?,
            properties: row.get(4)?,
            parent: row.get(5)?,
        })
    })?;
    let blocks = blocks.collect::<rusqlite::Result<Vec<_>>>()?;

    let parent_of: HashMap<String, Option<String>> = blocks
        .iter()
        .map(|block| (block.id.clone(), block.parent.clone()))
        .collect();
    let kind_of: HashMap<String, String> = blocks
        .iter()
        .map(|block| (block.id.clone(), block.kind.clone()))
        .collect();
    let mut kids: HashMap<Option<String>, Vec<String>> = HashMap::new();
    for block in &blocks {
        let parent = effective_parent(&block.id, &parent_of, &kind_of);
        kids.entry(parent).or_default().push(block.id.clone());
    }
    let mut nodes: HashMap<String, BlockNode> = blocks
        .into_iter()
        .map(|block| (block.id.clone(), block.node()))
        .collect();
    let mut tree = DocTree::new(doc.id.clone(), doc.title.clone());
    tree.children = children_under(None, &mut nodes, &kids);

    if let Err(error) = validate(&tree) {
        return Ok(Draft::Invalid(error.to_string()));
    }
    if let Err(error) = rules::check(&tree) {
        return Ok(Draft::Invalid(error.to_string()));
    }
    Ok(Draft::Ready(tree))
}

impl LegacyBlock {
    fn node(self) -> BlockNode {
        BlockNode {
            id: self.id,
            block_type: self.kind,
            // 旧库里的空串就是没有正文
            content: self.content.filter(|content| !content.is_empty()),
            reference: self.reference,
            // 属性不是合法 JSON 时当作没有，导入不该因为一行的属性坏掉就停
            props: serde_json::from_str(&self.properties).unwrap_or_default(),
            children: Vec::new(),
        }
    }
}

/// 一个块在新树里挂在谁下面：顺着旧的父链往上找，第一个能装子块的块。
/// 标题和别的叶子在路上被跳过，所以它们原来的孩子提升一层。
fn effective_parent(
    id: &str,
    parent_of: &HashMap<String, Option<String>>,
    kind_of: &HashMap<String, String>,
) -> Option<String> {
    let mut current = parent_of.get(id).cloned().flatten();
    let mut steps = 0;
    while let Some(candidate) = current {
        steps += 1;
        if steps > parent_of.len() {
            // 父链成环了，当根下的块
            return None;
        }
        let holds_children = kind_of
            .get(&candidate)
            .and_then(|kind| BlockType::from_tag(kind))
            .is_some_and(BlockType::is_structural);
        if holds_children {
            return Some(candidate);
        }
        current = parent_of.get(&candidate).cloned().flatten();
    }
    None
}

fn children_under(
    parent: Option<&str>,
    nodes: &mut HashMap<String, BlockNode>,
    kids: &HashMap<Option<String>, Vec<String>>,
) -> Vec<BlockNode> {
    let Some(ids) = kids.get(&parent.map(str::to_string)) else {
        return Vec::new();
    };
    ids.iter()
        .filter_map(|id| {
            // 名单里的 id 都来自同一批块，节点一定在；不在就说明旧库有重复的块 ID，跳过它
            let mut node = nodes.remove(id)?;
            node.children = children_under(Some(id), nodes, kids);
            Some(node)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    /// 一个建好了旧表的内存库
    fn legacy() -> Db {
        let db = wem_db::open_memory_db();
        {
            let conn = wem_db::lock_db(&db);
            for sql in LEGACY_DDL {
                conn.execute_batch(sql).unwrap();
            }
        }
        db
    }

    /// 旧库建表的语句，照搬自已删除的旧存储。用户机器上的旧库就是长这样，
    /// 导入的用例要对着真的表结构跑，不能凭印象另写一套
    const LEGACY_DDL: [&str; 3] = [
        "CREATE TABLE IF NOT EXISTS knowledge_documents (
            doc_id          TEXT PRIMARY KEY,
            title           TEXT NOT NULL DEFAULT '',
            icon            TEXT,
            parent_doc_id   TEXT,
            file_ids        TEXT NOT NULL DEFAULT '[]',
            tags            TEXT NOT NULL DEFAULT '[]',
            created         TEXT NOT NULL,
            modified        TEXT NOT NULL,
            author          TEXT NOT NULL DEFAULT 'system',
            permission      TEXT
        );",
        "CREATE TABLE IF NOT EXISTS knowledge_blocks (
            block_id        TEXT PRIMARY KEY,
            doc_id          TEXT NOT NULL,
            block_type      TEXT NOT NULL,
            content         TEXT,
            properties      TEXT NOT NULL DEFAULT '{}',
            ref_id          TEXT,
            sort            TEXT NOT NULL DEFAULT 'a0',
            indent          INTEGER NOT NULL DEFAULT 0,
            created         TEXT NOT NULL,
            modified        TEXT NOT NULL,
            author          TEXT NOT NULL DEFAULT 'system'
        );",
        "CREATE TABLE IF NOT EXISTS block_tree_index (
            block_id  TEXT PRIMARY KEY,
            doc_id    TEXT NOT NULL,
            parent_id TEXT,
            level     INTEGER NOT NULL DEFAULT 0,
            hpath     TEXT NOT NULL DEFAULT ''
        );",
    ];

    fn add_doc(db: &Db, id: &str, title: &str, parent: Option<&str>) {
        wem_db::lock_db(db)
            .execute(
                "INSERT INTO knowledge_documents (doc_id, title, parent_doc_id, created, modified)
                 VALUES (?1, ?2, ?3, '旧', '旧')",
                params![id, title, parent],
            )
            .unwrap();
    }

    /// 加一个块，并在旧的派生索引里写下它推出来的父块
    fn add_block(db: &Db, id: &str, doc: &str, kind: &str, sort: &str, parent: Option<&str>) {
        let conn = wem_db::lock_db(db);
        conn.execute(
            "INSERT INTO knowledge_blocks (block_id, doc_id, block_type, content, sort, created, modified)
             VALUES (?1, ?2, ?3, '', ?4, '旧', '旧')",
            params![id, doc, kind, sort],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO block_tree_index (block_id, doc_id, parent_id) VALUES (?1, ?2, ?3)",
            params![id, doc, parent],
        )
        .unwrap();
    }

    /// 一棵子树的 ID，按阅读顺序
    fn ids(node: &BlockNode) -> Vec<String> {
        let mut all = vec![node.id.clone()];
        for child in &node.children {
            all.extend(ids(child));
        }
        all
    }

    fn top_level(tree: &DocTree) -> Vec<String> {
        tree.children.iter().map(|node| node.id.clone()).collect()
    }

    #[test]
    fn an_empty_legacy_database_is_recognised_and_can_be_dropped() {
        let db = legacy();
        assert!(has_legacy(&db).unwrap(), "刚建好的旧表还在");

        let root = tempfile::tempdir().unwrap();
        let import = import_legacy(&db, root.path()).unwrap();
        assert!(
            import.documents.is_empty() && import.skipped.is_empty(),
            "旧库是空的，没有什么可导"
        );

        drop_legacy_tables(&db).unwrap();
        assert!(!has_legacy(&db).unwrap(), "删掉之后不再是旧库");
        assert!(
            import_legacy(&db, root.path())
                .unwrap()
                .documents
                .is_empty()
        );
        drop_legacy_tables(&db).unwrap();
    }

    #[test]
    fn flat_blocks_become_a_tree_and_headings_let_go_of_their_children() {
        let db = legacy();
        add_doc(&db, "d-a", "甲", None);
        add_block(&db, "h1", "d-a", "heading", "a0", None);
        add_block(&db, "p1", "d-a", "paragraph", "a2", Some("h1"));
        add_block(&db, "l", "d-a", "list", "a4", None);
        add_block(&db, "i", "d-a", "list_item", "a6", Some("l"));
        add_block(&db, "p2", "d-a", "paragraph", "a8", Some("i"));
        add_block(&db, "p3", "d-a", "paragraph", "b0", None);
        let root = tempfile::tempdir().unwrap();

        let import = import_legacy(&db, root.path()).unwrap();
        assert_eq!(import.documents, vec![PathBuf::from("甲.wemd")]);
        assert!(import.skipped.is_empty(), "{:?}", import.skipped);

        let tree = Package::open(&root.path().join("甲.wemd")).unwrap().doc;
        assert_eq!(tree.title, "甲");
        assert_eq!(top_level(&tree), ["h1", "p1", "l", "p3"]);
        assert_eq!(ids(tree.get("l").unwrap()), ["l", "i", "p2"]);
    }

    #[test]
    fn subdocuments_go_into_their_parents_folder_and_names_do_not_collide() {
        let db = legacy();
        add_doc(&db, "d-a", "甲", None);
        add_doc(&db, "d-b", "乙", Some("d-a"));
        add_doc(&db, "d-c", "甲", None);
        add_doc(&db, "d-d", "a/b:c", None);
        add_doc(&db, "d-e", "戊", Some("旧库里没有这篇父文档"));
        let root = tempfile::tempdir().unwrap();

        let import = import_legacy(&db, root.path()).unwrap();
        // 路径在 Windows 上拼出来是反斜杠，统一写成斜杠再比
        let mut written: Vec<String> = import
            .documents
            .iter()
            .map(|path| path.to_string_lossy().replace('\\', "/"))
            .collect();
        written.sort();
        assert_eq!(
            written,
            [
                "a_b_c.wemd",
                "戊.wemd",
                "甲 (2).wemd",
                "甲.wemd",
                "甲/乙.wemd"
            ]
        );
    }

    #[test]
    fn a_document_that_breaks_the_rules_is_skipped_and_reported() {
        let db = legacy();
        add_doc(&db, "d-a", "好", None);
        add_block(&db, "p", "d-a", "paragraph", "a0", None);
        add_doc(&db, "d-b", "坏", None);
        add_block(&db, "l", "d-b", "list", "a0", None);
        add_block(&db, "q", "d-b", "paragraph", "a2", Some("l"));
        let root = tempfile::tempdir().unwrap();

        let import = import_legacy(&db, root.path()).unwrap();
        assert_eq!(import.documents, vec![PathBuf::from("好.wemd")]);
        assert_eq!(import.skipped.len(), 1);
        assert_eq!(import.skipped[0].title, "坏");
        assert!(
            import.skipped[0].reason.contains("列表只能装列表项"),
            "{}",
            import.skipped[0].reason
        );
        assert!(!root.path().join("坏.wemd").exists());
    }

    #[test]
    fn importing_twice_writes_the_same_files_again() {
        let db = legacy();
        add_doc(&db, "d-a", "甲", None);
        add_block(&db, "p", "d-a", "paragraph", "a0", None);
        add_doc(&db, "d-b", "甲", None);
        add_block(&db, "q", "d-b", "paragraph", "a0", None);
        let root = tempfile::tempdir().unwrap();

        let first = import_legacy(&db, root.path()).unwrap();
        let again = import_legacy(&db, root.path()).unwrap();
        assert_eq!(first.documents, again.documents);
        let mut on_disk: Vec<String> = std::fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        on_disk.sort();
        assert_eq!(on_disk, ["甲 (2).wemd", "甲.wemd"]);
    }

    #[test]
    fn without_legacy_tables_nothing_happens() {
        let db = wem_db::open_memory_db();
        let root = tempfile::tempdir().unwrap();
        assert_eq!(import_legacy(&db, root.path()).unwrap(), Import::default());
    }
}
