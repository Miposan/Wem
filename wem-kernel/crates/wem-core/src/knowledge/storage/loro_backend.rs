//! Loro 后端 — 用 Loro 实现 [`DocumentStore`] / [`BlockStore`]
//!
//! - **文档树索引 Doc**：`LoroMap "documents"`，key = doc_id → `ensure_mergeable_map`
//!   （字段子 map，字段级 LWW；file_ids/tags 为 `ensure_mergeable_list` 元素级 CRDT）
//! - **各内容 Doc**：`LoroTree "blocks"`，节点 = block（按 doc_id 缓存）
//!
//! 文档树用 LoroMap（ensure_mergeable）而非 LoroTree：层级浅、移动低频，Movable Tree 的
//! Kleppmann 算法/fractional index 过度。但「个人 + agent + 多端」下 agent 是并发源——
//! agent 改 file_ids、用户改 title 必须共存，所以字段级 LWW（非整 doc blob）。file_ids/tags
//! 用元素级 CRDT（两端各挂不同文件/标签都保留）。内容树（block 频繁移动/嵌套/排序）才用 LoroTree。
//!
//! 文件夹语义：parent_doc_id 字段引用组装层级；移动 = 改字段（LWW 收敛无环）；删除 = 级联子孙。
//! Loro 被封装在本文件内部，领域层只依赖 trait。持久化见 [`persistence`]。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use loro::{LoroDoc, LoroMap, LoroTree, TreeID, TreeParentId};

use crate::knowledge::model::{Block, BlockProperties, BlockType, Document, MoveTarget};

use super::persistence;
use super::{BlockStore, DocumentStore, StoreError};

const INDEX_MAP: &str = "documents";
const CONTENT_TREE: &str = "blocks";
const F_DOC_ID: &str = "doc_id";
const F_PARENT: &str = "parent_doc_id";
const F_TITLE: &str = "title";
const F_ICON: &str = "icon";
const F_FILE_IDS: &str = "file_ids";
const F_TAGS: &str = "tags";
const F_CREATED: &str = "created";
const F_MODIFIED: &str = "modified";
const F_AUTHOR: &str = "author";
/// 权限预留（当前 None=无限制；未来 daemon 仲裁 r/w/删）。schema 占位，不实做逻辑。
const F_PERMISSION: &str = "permission";

const F_BLOCK_ID: &str = "block_id";
const F_TYPE: &str = "block_type";
const F_CONTENT: &str = "content";
const F_REF: &str = "ref_id";
const F_PROPERTIES: &str = "properties";

/// Loro 后端
pub struct LoroBackend {
    data_root: PathBuf,
    index_doc: Arc<Mutex<LoroDoc>>,
    content_docs: Mutex<HashMap<String, Arc<Mutex<LoroDoc>>>>,
    block_map: Mutex<HashMap<String, HashMap<String, TreeID>>>,
}

impl LoroBackend {
    pub fn new(data_root: impl AsRef<std::path::Path>) -> Self {
        let data_root = data_root.as_ref().to_path_buf();
        let index_doc = LoroDoc::new();
        if let Err(e) = persistence::load_index(&data_root, &index_doc) {
            tracing::warn!("knowledge index 快照加载失败（用空文档启动）: {e}");
        }
        Self {
            data_root,
            index_doc: Arc::new(Mutex::new(index_doc)),
            content_docs: Mutex::new(HashMap::new()),
            block_map: Mutex::new(HashMap::new()),
        }
    }

    fn content_doc(&self, doc_id: &str) -> Result<Arc<Mutex<LoroDoc>>, StoreError> {
        let mut cache = self.content_docs.lock().unwrap();
        if let Some(d) = cache.get(doc_id) {
            return Ok(d.clone());
        }
        let doc = LoroDoc::new();
        doc.get_tree(CONTENT_TREE).enable_fractional_index(0);
        if let Err(e) = persistence::load_content(&self.data_root, doc_id, &doc) {
            tracing::warn!("knowledge content[{doc_id}] 快照加载失败（用空文档启动）: {e}");
        }
        let arc = Arc::new(Mutex::new(doc));
        cache.insert(doc_id.to_string(), arc.clone());
        Ok(arc)
    }

    /// 内部版本：调用者已持有 `arc.lock()`（即 doc/tree 锁）时使用。
    /// 仅查 block_map 缓存 + scan，**不获取 arc 锁**（避免 Rust 标准 Mutex 不可重入死锁）。
    fn block_tid_locked(&self, doc_id: &str, block_id: &str, tree: &LoroTree) -> Option<TreeID> {
        // 缓存快速路径：提取值后立即 drop MutexGuard，防止后续 stale-remove 重入死锁
        let cached = {
            let map = self.block_map.lock().unwrap();
            map.get(doc_id).and_then(|m| m.get(block_id)).copied()
        }; // MutexGuard 在此释放
        if let Some(tid) = cached {
            if !matches!(tree.parent(tid), Some(TreeParentId::Deleted)) {
                return Some(tid);
            }
            // 缓存失效（节点已被删）：移除 stale entry
            if let Some(m) = self.block_map.lock().unwrap().get_mut(doc_id) {
                m.remove(block_id);
            }
        }
        // 扫描 nodes（已跳过已删除节点）
        for tid in tree.nodes() {
            if matches!(tree.parent(tid), Some(TreeParentId::Deleted)) {
                continue;
            }
            if let Ok(map) = tree.get_meta(tid) {
                if let Some(v) = map.get(F_BLOCK_ID) {
                    if v.into_value().ok()?.into_string().ok()?.as_ref() == block_id {
                        // 缓存命中：复用 register_block（已处理 entry.or_default）
                        self.register_block(doc_id, block_id, tid);
                        return Some(tid);
                    }
                }
            }
        }
        None
    }

    fn register_block(&self, doc_id: &str, block_id: &str, tid: TreeID) {
        self.block_map
            .lock()
            .unwrap()
            .entry(doc_id.to_string())
            .or_default()
            .insert(block_id.to_string(), tid);
    }

    fn documents_map(idx: &LoroDoc) -> LoroMap {
        idx.get_map(INDEX_MAP)
    }

    /// 取某 doc 的字段子 map（ensure_mergeable_map，doc 须已存在）。
    fn doc_fields(docs: &LoroMap, doc_id: &str) -> Result<LoroMap, StoreError> {
        docs.ensure_mergeable_map(doc_id).map_err(loro_err)
    }

    /// 收集 doc_id 的所有子孙 doc_id（沿 parent 链向上能到达 doc_id 的）。
    /// 用于级联删除。LoroMap 无树关系，靠 parent 字段遍历。
    fn collect_descendants(docs: &LoroMap, root: &str) -> Vec<String> {
        let keys: Vec<String> = docs
            .get_deep_value()
            .as_map()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        let parent_of = |id: &str| -> Option<String> {
            docs.ensure_mergeable_map(id).ok().and_then(|f| str_from(&f, F_PARENT))
        };
        let mut out = Vec::new();
        for key in &keys {
            if key == root {
                continue;
            }
            let mut cur = parent_of(key);
            while let Some(p) = cur {
                if p == root {
                    out.push(key.clone());
                    break;
                }
                cur = parent_of(&p);
            }
        }
        out
    }
}

// ─── 转换辅助 ──────────────────────────────────────────────────

fn str_from(map: &LoroMap, key: &str) -> Option<String> {
    map.get(key)?.into_value().ok()?.into_string().ok().map(|s| s.to_string())
}

fn parent_block_id_str(tree: &LoroTree, tid: TreeID) -> Option<String> {
    match tree.parent(tid) {
        Some(TreeParentId::Node(parent_tid)) => {
            let map = tree.get_meta(parent_tid).ok()?;
            str_from(&map, F_BLOCK_ID)
        }
        _ => None,
    }
}

/// 从字段子 map 组装 Document（标量字段级 + 数组元素级，全 CRDT 结构）。
fn doc_from_fields(fields: &LoroMap) -> Option<Document> {
    Some(Document {
        doc_id: str_from(fields, F_DOC_ID)?,
        title: str_from(fields, F_TITLE).unwrap_or_default(),
        icon: str_from(fields, F_ICON),
        file_ids: loro_list_strings(fields, F_FILE_IDS),
        tags: loro_list_strings(fields, F_TAGS),
        parent_doc_id: str_from(fields, F_PARENT),
        created: str_from(fields, F_CREATED).unwrap_or_default(),
        modified: str_from(fields, F_MODIFIED).unwrap_or_default(),
        author: str_from(fields, F_AUTHOR).unwrap_or_else(|| "system".into()),
        permission: str_from(fields, F_PERMISSION),
    })
}

/// 读 ensure_mergeable_list 字段 → Vec<String>（不存在/损坏返回空）。
fn loro_list_strings(fields: &LoroMap, key: &str) -> Vec<String> {
    let list = match fields.ensure_mergeable_list(key) {
        Ok(l) => l,
        Err(_) => return Vec::new(),
    };
    let mut out = Vec::with_capacity(list.len());
    for i in 0..list.len() {
        if let Some(v) = list.get(i) {
            if let Some(s) = v.into_value().ok().and_then(|lv| lv.into_string().ok()) {
                out.push(s.to_string());
            }
        }
    }
    out
}

/// 把 Document 写入字段子 map（标量 insert + 数组 ensure_mergeable_list 重建）。
fn write_doc_fields(fields: &LoroMap, doc: &Document) -> Result<(), StoreError> {
    fields.insert(F_DOC_ID, doc.doc_id.as_str()).map_err(loro_err)?;
    fields.insert(F_TITLE, doc.title.as_str()).map_err(loro_err)?;
    if let Some(icon) = &doc.icon {
        fields.insert(F_ICON, icon.as_str()).map_err(loro_err)?;
    }
    if let Some(parent) = &doc.parent_doc_id {
        fields.insert(F_PARENT, parent.as_str()).map_err(loro_err)?;
    }
    write_string_list(fields, F_FILE_IDS, &doc.file_ids)?;
    write_string_list(fields, F_TAGS, &doc.tags)?;
    fields.insert(F_CREATED, doc.created.as_str()).map_err(loro_err)?;
    fields.insert(F_MODIFIED, doc.modified.as_str()).map_err(loro_err)?;
    fields.insert(F_AUTHOR, doc.author.as_str()).map_err(loro_err)?;
    if let Some(perm) = &doc.permission {
        fields.insert(F_PERMISSION, perm.as_str()).map_err(loro_err)?;
    }
    Ok(())
}

/// 把字符串数组写入 ensure_mergeable_list（先清空再追加；元素级 CRDT）。
fn write_string_list(fields: &LoroMap, key: &str, values: &[String]) -> Result<(), StoreError> {
    let list = fields.ensure_mergeable_list(key).map_err(loro_err)?;
    let len = list.len();
    if len > 0 {
        list.delete(0, len).map_err(loro_err)?;
    }
    for v in values {
        list.insert(list.len(), v.as_str()).map_err(loro_err)?;
    }
    Ok(())
}

fn block_type_from_str(s: &str) -> BlockType {
    serde_json::from_str(&format!("\"{s}\"")).unwrap_or(BlockType::Paragraph)
}

fn block_from_node(tree: &LoroTree, tid: TreeID, doc_id: &str) -> Option<Block> {
    let map = tree.get_meta(tid).ok()?;
    Some(Block {
        block_id: str_from(&map, F_BLOCK_ID)?,
        block_type: block_type_from_str(&str_from(&map, F_TYPE).unwrap_or_else(|| "paragraph".into())),
        properties: json_from(&map, F_PROPERTIES).unwrap_or_default(),
        content: str_from(&map, F_CONTENT),
        ref_id: str_from(&map, F_REF),
        parent_block_id: parent_block_id_str(tree, tid),
        doc_id: doc_id.to_string(),
        created: str_from(&map, F_CREATED).unwrap_or_default(),
        modified: str_from(&map, F_MODIFIED).unwrap_or_default(),
        author: str_from(&map, F_AUTHOR).unwrap_or_else(|| "system".into()),
    })
}

fn json_from<T: serde::de::DeserializeOwned>(map: &LoroMap, key: &str) -> Option<T> {
    serde_json::from_str(&str_from(map, key)?).ok()
}

fn write_block_meta(map: &LoroMap, b: &Block) -> Result<(), StoreError> {
    map.insert(F_BLOCK_ID, b.block_id.as_str()).map_err(loro_err)?;
    map.insert(F_TYPE, b.block_type.as_str()).map_err(loro_err)?;
    if let Some(c) = &b.content {
        map.insert(F_CONTENT, c.as_str()).map_err(loro_err)?;
    }
    if let Some(r) = &b.ref_id {
        map.insert(F_REF, r.as_str()).map_err(loro_err)?;
    }
    if !b.properties.is_empty() {
        let json =
            serde_json::to_string(&b.properties).map_err(|e| StoreError::Loro(e.to_string()))?;
        map.insert(F_PROPERTIES, json.as_str()).map_err(loro_err)?;
    }
    map.insert(F_CREATED, b.created.as_str()).map_err(loro_err)?;
    map.insert(F_MODIFIED, b.modified.as_str()).map_err(loro_err)?;
    map.insert(F_AUTHOR, b.author.as_str()).map_err(loro_err)?;
    Ok(())
}

fn loro_err(e: loro::LoroError) -> StoreError {
    StoreError::Loro(format!("{e:?}"))
}

/// 按物理树 DFS 前序遍历：从 `parent` 的 children（fractional index 排序）递归。
/// 用于 `list_blocks` 输出可渲染顺序的扁平块列表。
fn walk_children(
    tree: &LoroTree,
    parent: TreeParentId,
    doc_id: &str,
    out: &mut Vec<Block>,
) {
    if let Some(children) = tree.children(parent) {
        for tid in children {
            if let Some(b) = block_from_node(tree, tid, doc_id) {
                out.push(b);
            }
            walk_children(tree, TreeParentId::Node(tid), doc_id, out);
        }
    }
}

/// 收集 `root_tid` 的所有子孙 TreeID（含直接子块与后代；不包含 root 自身）。
/// 用于 delete_block 级联删除子块。
fn collect_block_descendants(tree: &LoroTree, root_tid: TreeID) -> Vec<TreeID> {
    let mut out = Vec::new();
    fn collect(tree: &LoroTree, tid: TreeID, out: &mut Vec<TreeID>) {
        if let Some(children) = tree.children(TreeParentId::Node(tid)) {
            for c_tid in children {
                out.push(c_tid);
                collect(tree, c_tid, out);
            }
        }
    }
    collect(tree, root_tid, &mut out);
    out
}

// ─── DocumentStore（文档树 = LoroMap，doc_id → 字段子 map）─────────

impl DocumentStore for LoroBackend {
    fn create_document(&self, doc: &Document) -> Result<(), StoreError> {
        let idx = self.index_doc.lock().unwrap();
        let docs = Self::documents_map(&idx);
        if docs.get(&doc.doc_id).is_some() {
            return Err(StoreError::DocumentNotFound(format!("{}(已存在)", doc.doc_id)));
        }
        if let Some(p) = &doc.parent_doc_id {
            if docs.get(p).is_none() {
                return Err(StoreError::ParentNotFound(p.clone()));
            }
        }
        let fields = Self::doc_fields(&docs, &doc.doc_id)?;
        write_doc_fields(&fields, doc)?;
        idx.commit();
        Ok(())
    }

    fn get_document(&self, doc_id: &str) -> Result<Option<Document>, StoreError> {
        let idx = self.index_doc.lock().unwrap();
        let docs = Self::documents_map(&idx);
        if docs.get(doc_id).is_none() {
            return Ok(None);
        }
        Ok(doc_from_fields(&Self::doc_fields(&docs, doc_id)?))
    }

    fn list_children(&self, parent_doc_id: Option<&str>) -> Result<Vec<Document>, StoreError> {
        let idx = self.index_doc.lock().unwrap();
        let docs = Self::documents_map(&idx);
        let keys: Vec<String> = docs
            .get_deep_value()
            .as_map()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        let mut out = Vec::new();
        for key in &keys {
            if let Ok(fields) = Self::doc_fields(&docs, key) {
                if let Some(doc) = doc_from_fields(&fields) {
                    if doc.parent_doc_id.as_deref() == parent_doc_id {
                        out.push(doc);
                    }
                }
            }
        }
        out.sort_by(|a, b| b.modified.cmp(&a.modified));
        Ok(out)
    }

    fn list_all_documents(&self) -> Result<Vec<Document>, StoreError> {
        let idx = self.index_doc.lock().unwrap();
        let docs = Self::documents_map(&idx);
        let keys: Vec<String> = docs
            .get_deep_value()
            .as_map()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        let mut out = Vec::new();
        for key in &keys {
            if let Ok(fields) = Self::doc_fields(&docs, key) {
                if let Some(doc) = doc_from_fields(&fields) {
                    out.push(doc);
                }
            }
        }
        Ok(out)
    }

    fn rename_document(&self, doc_id: &str, title: &str) -> Result<(), StoreError> {
        let idx = self.index_doc.lock().unwrap();
        let docs = Self::documents_map(&idx);
        if docs.get(doc_id).is_none() {
            return Err(StoreError::DocumentNotFound(doc_id.into()));
        }
        Self::doc_fields(&docs, doc_id)?.insert(F_TITLE, title).map_err(loro_err)?;
        idx.commit();
        Ok(())
    }

    fn move_document(&self, doc_id: &str, new_parent: Option<&str>) -> Result<(), StoreError> {
        let idx = self.index_doc.lock().unwrap();
        let docs = Self::documents_map(&idx);
        if docs.get(doc_id).is_none() {
            return Err(StoreError::DocumentNotFound(doc_id.into()));
        }
        let fields = Self::doc_fields(&docs, doc_id)?;
        match new_parent {
            Some(p) => {
                if docs.get(p).is_none() {
                    return Err(StoreError::ParentNotFound(p.into()));
                }
                fields.insert(F_PARENT, p).map_err(loro_err)?;
            }
            None => {
                fields.delete(F_PARENT).map_err(loro_err)?;
            }
        }
        idx.commit();
        Ok(())
    }

    fn delete_document(&self, doc_id: &str) -> Result<(), StoreError> {
        let descendants = {
            let idx = self.index_doc.lock().unwrap();
            let docs = Self::documents_map(&idx);
            if docs.get(doc_id).is_none() {
                return Err(StoreError::DocumentNotFound(doc_id.into()));
            }
            // 级联删子孙（文件夹语义）+ 自身
            let mut victims = Self::collect_descendants(&docs, doc_id);
            victims.push(doc_id.to_string());
            for id in &victims {
                docs.delete(id).map_err(loro_err)?;
            }
            idx.commit();
            victims
        };
        // 清理已加载的内容 LoroDoc 副本与 block_id→TreeID 缓存
        let mut cache = self.content_docs.lock().unwrap();
        let mut bm = self.block_map.lock().unwrap();
        for id in &descendants {
            cache.remove(id);
            bm.remove(id);
        }
        Ok(())
    }

    fn mount_file(&self, doc_id: &str, file_id: &str) -> Result<(), StoreError> {
        self.toggle_file(doc_id, file_id, true)
    }

    fn unmount_file(&self, doc_id: &str, file_id: &str) -> Result<(), StoreError> {
        self.toggle_file(doc_id, file_id, false)
    }
}

// ─── 文件挂载（file_ids = ensure_mergeable_list，元素级增删）─────────

impl LoroBackend {
    fn toggle_file(&self, doc_id: &str, file_id: &str, add: bool) -> Result<(), StoreError> {
        let idx = self.index_doc.lock().unwrap();
        let docs = Self::documents_map(&idx);
        if docs.get(doc_id).is_none() {
            return Err(StoreError::DocumentNotFound(doc_id.into()));
        }
        let fields = Self::doc_fields(&docs, doc_id)?;
        let list = fields.ensure_mergeable_list(F_FILE_IDS).map_err(loro_err)?;
        // 找已存在的索引
        let mut idx_existing: Option<usize> = None;
        for i in 0..list.len() {
            if list
                .get(i)
                .and_then(|v| v.into_value().ok().and_then(|lv| lv.into_string().ok()))
                .map(|s| s.to_string())
                .as_deref()
                == Some(file_id)
            {
                idx_existing = Some(i);
                break;
            }
        }
        if add {
            if idx_existing.is_none() {
                list.insert(list.len(), file_id).map_err(loro_err)?;
            }
        } else if let Some(i) = idx_existing {
            list.delete(i, 1).map_err(loro_err)?;
        }
        idx.commit();
        Ok(())
    }
}

// ─── BlockStore（内容树 = LoroTree）─────────────────────────────

impl BlockStore for LoroBackend {
    fn create_block(&self, block: &Block) -> Result<(), StoreError> {
        let arc = self.content_doc(&block.doc_id)?;
        let doc = arc.lock().unwrap();
        let tree = doc.get_tree(CONTENT_TREE);
        let parent_tid = match &block.parent_block_id {
            Some(p) => Some(self.block_tid_locked(&block.doc_id, p, &tree).ok_or(StoreError::ParentNotFound(p.clone()))?),
            None => None,
        };
        let tid = tree.create(parent_tid).map_err(loro_err)?;
        write_block_meta(&tree.get_meta(tid).map_err(loro_err)?, block)?;
        self.register_block(&block.doc_id, &block.block_id, tid);
        doc.commit();
        Ok(())
    }

    fn get_block(&self, doc_id: &str, block_id: &str) -> Result<Option<Block>, StoreError> {
        let arc = self.content_doc(doc_id)?;
        let doc = arc.lock().unwrap();
        let tree = doc.get_tree(CONTENT_TREE);
        Ok(self.block_tid_locked(doc_id, block_id, &tree).and_then(|tid| block_from_node(&tree, tid, doc_id)))
    }

    fn update_block(
        &self,
        doc_id: &str,
        block_id: &str,
        block_type: Option<BlockType>,
        content: Option<&str>,
        properties: Option<&BlockProperties>,
    ) -> Result<(), StoreError> {
        let arc = self.content_doc(doc_id)?;
        let doc = arc.lock().unwrap();
        let tree = doc.get_tree(CONTENT_TREE);
        let tid = self.block_tid_locked(doc_id, block_id, &tree).ok_or(StoreError::BlockNotFound(block_id.into()))?;
        let meta = tree.get_meta(tid).map_err(loro_err)?;
        if let Some(bt) = block_type {
            meta.insert(F_TYPE, bt.as_str()).map_err(loro_err)?;
        }
        if let Some(c) = content {
            meta.insert(F_CONTENT, c).map_err(loro_err)?;
        }
        if let Some(props) = properties {
            if props.is_empty() {
                meta.delete(F_PROPERTIES).map_err(loro_err)?;
            } else {
                let json = serde_json::to_string(props).map_err(|e| StoreError::Loro(e.to_string()))?;
                meta.insert(F_PROPERTIES, json.as_str()).map_err(loro_err)?;
            }
        }
        // 更新修改时间
        let now = format!("{}", std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0));
        meta.insert(F_MODIFIED, now.as_str()).map_err(loro_err)?;
        doc.commit();
        Ok(())
    }

    fn update_block_content(&self, doc_id: &str, block_id: &str, content: &str) -> Result<(), StoreError> {
        let arc = self.content_doc(doc_id)?;
        let doc = arc.lock().unwrap();
        let tree = doc.get_tree(CONTENT_TREE);
        let tid = self.block_tid_locked(doc_id, block_id, &tree).ok_or(StoreError::BlockNotFound(block_id.into()))?;
        tree.get_meta(tid).map_err(loro_err)?.insert(F_CONTENT, content).map_err(loro_err)?;
        doc.commit();
        Ok(())
    }

    fn update_block_type(
        &self,
        doc_id: &str,
        block_id: &str,
        block_type: BlockType,
    ) -> Result<(), StoreError> {
        let arc = self.content_doc(doc_id)?;
        let doc = arc.lock().unwrap();
        let tree = doc.get_tree(CONTENT_TREE);
        let tid = self.block_tid_locked(doc_id, block_id, &tree).ok_or(StoreError::BlockNotFound(block_id.into()))?;
        tree.get_meta(tid)
            .map_err(loro_err)?
            .insert(F_TYPE, block_type.as_str())
            .map_err(loro_err)?;
        doc.commit();
        Ok(())
    }

    fn update_block_properties(
        &self,
        doc_id: &str,
        block_id: &str,
        props: &BlockProperties,
    ) -> Result<(), StoreError> {
        let arc = self.content_doc(doc_id)?;
        let doc = arc.lock().unwrap();
        let tree = doc.get_tree(CONTENT_TREE);
        let tid = self.block_tid_locked(doc_id, block_id, &tree).ok_or(StoreError::BlockNotFound(block_id.into()))?;
        let map = tree.get_meta(tid).map_err(loro_err)?;
        if props.is_empty() {
            map.delete(F_PROPERTIES).map_err(loro_err)?;
        } else {
            let json = serde_json::to_string(props).map_err(|e| StoreError::Loro(e.to_string()))?;
            map.insert(F_PROPERTIES, json.as_str()).map_err(loro_err)?;
        }
        doc.commit();
        Ok(())
    }

    fn move_block(&self, doc_id: &str, block_id: &str, target: MoveTarget) -> Result<(), StoreError> {
        let arc = self.content_doc(doc_id)?;
        let doc = arc.lock().unwrap();
        let tree = doc.get_tree(CONTENT_TREE);
        let tid = self.block_tid_locked(doc_id, block_id, &tree).ok_or(StoreError::BlockNotFound(block_id.into()))?;
        match target {
            MoveTarget::Child(parent) => {
                let parent_tid = match parent.as_deref() {
                    Some(p) => {
                        Some(self.block_tid_locked(doc_id, p, &tree).ok_or(StoreError::ParentNotFound(p.into()))?)
                    }
                    None => None,
                };
                tree.mov(tid, parent_tid).map_err(loro_err)?;
            }
            MoveTarget::Before(sibling) => {
                let sib = self
                    .block_tid_locked(doc_id, &sibling, &tree)
                    .ok_or(StoreError::BlockNotFound(sibling.clone()))?;
                tree.mov_before(tid, sib).map_err(loro_err)?;
            }
            MoveTarget::After(sibling) => {
                let sib = self
                    .block_tid_locked(doc_id, &sibling, &tree)
                    .ok_or(StoreError::BlockNotFound(sibling.clone()))?;
                tree.mov_after(tid, sib).map_err(loro_err)?;
            }
        }
        doc.commit();
        Ok(())
    }

    fn delete_block(&self, doc_id: &str, block_id: &str) -> Result<(), StoreError> {
        let arc = self.content_doc(doc_id)?;
        let doc = arc.lock().unwrap();
        let tree = doc.get_tree(CONTENT_TREE);
        let tid = self.block_tid_locked(doc_id, block_id, &tree).ok_or(StoreError::BlockNotFound(block_id.into()))?;
        // 级联删除子块（与 delete_document 一致：删除文件夹语义）
        let descendants = collect_block_descendants(&tree, tid);
        let descendant_ids: Vec<String> = descendants
            .iter()
            .filter_map(|d_tid| block_from_node(&tree, *d_tid, doc_id).map(|b| b.block_id))
            .collect();
        for d_tid in &descendants {
            tree.delete(*d_tid).map_err(loro_err)?;
        }
        tree.delete(tid).map_err(loro_err)?;
        doc.commit();
        drop(doc);
        // 失效 block_id → TreeID 缓存
        let mut map = self.block_map.lock().unwrap();
        if let Some(m) = map.get_mut(doc_id) {
            m.remove(block_id);
            for id in &descendant_ids {
                m.remove(id);
            }
        }
        Ok(())
    }

    fn list_blocks(&self, doc_id: &str) -> Result<Vec<Block>, StoreError> {
        let arc = self.content_doc(doc_id)?;
        let doc = arc.lock().unwrap();
        let tree = doc.get_tree(CONTENT_TREE);
        // 按物理树 DFS 前序遍历（children 已按 fractional index 排序，且自动排除
        // 已删除节点 —— 删除后节点 parent 变为 TreeParentId::Deleted，不在 Root/Node 下）。
        let mut out = Vec::new();
        walk_children(&tree, TreeParentId::Root, doc_id, &mut out);
        Ok(out)
    }
}

// ─── 同步原语（Loro 同步网关用）─────────────────────────────────

impl LoroBackend {
    pub fn doc_handle(&self, doc_id: &str) -> Result<Arc<Mutex<LoroDoc>>, StoreError> {
        if doc_id == "index" {
            Ok(self.index_doc.clone())
        } else {
            self.content_doc(doc_id)
        }
    }

    pub fn export_snapshot(&self, doc_id: &str) -> Result<Vec<u8>, StoreError> {
        let arc = self.doc_handle(doc_id)?;
        let doc = arc.lock().unwrap();
        doc.export(loro::ExportMode::Snapshot)
            .map_err(|e| StoreError::Loro(format!("{e:?}")))
    }

    pub fn import_update(&self, doc_id: &str, bytes: &[u8]) -> Result<(), StoreError> {
        let arc = self.doc_handle(doc_id)?;
        let doc = arc.lock().unwrap();
        doc.import(bytes).map_err(|e| StoreError::Loro(format!("{e:?}")))?;
        Ok(())
    }
}

// ─── 持久化 ────────────────────────────────────────────────────

impl LoroBackend {
    pub fn persist_all(&self) -> Result<(), StoreError> {
        let index_bytes = {
            let idx = self.index_doc.lock().unwrap();
            idx.export(loro::ExportMode::Snapshot)
                .map_err(|e| StoreError::Loro(format!("{e:?}")))?
        };
        let content_bytes: Result<Vec<(String, Vec<u8>)>, StoreError> = {
            let cache = self.content_docs.lock().unwrap();
            cache
                .iter()
                .map(|(doc_id, arc)| {
                    let doc = arc.lock().unwrap();
                    let bytes = doc
                        .export(loro::ExportMode::Snapshot)
                        .map_err(|e| StoreError::Loro(format!("{e:?}")))?;
                    Ok((doc_id.clone(), bytes))
                })
                .collect()
        };
        let content_bytes = content_bytes?;
        persistence::save_index_bytes(&self.data_root, &index_bytes)?;
        for (doc_id, bytes) in content_bytes {
            persistence::save_content_bytes(&self.data_root, &doc_id, &bytes)?;
        }
        Ok(())
    }
}
