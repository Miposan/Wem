//! Loro 后端 — 用 LoroTree 实现 [`DocumentStore`] / [`BlockStore`]
//!
//! - **文档树索引 Doc**：一棵 LoroTree `"documents"`，节点 = document（常驻）
//! - **各内容 Doc**：一棵 LoroTree `"blocks"`，节点 = block（按 doc_id 缓存）
//!
//! Loro 被封装在本文件内部，领域层只依赖 trait，不直接接触 Loro API。
//! 叶子文本 = LoroMap string 字段；结构属性（properties / file_ids / tags）
//! 序列化为 JSON 存 LoroMap 字段；持久化见 [`persistence`]。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use loro::{LoroDoc, LoroMap, LoroTree, TreeID, TreeParentId};

use crate::knowledge::model::{Block, BlockProperties, BlockType, Document};

use super::persistence;
use super::{BlockStore, DocumentStore, StoreError};

const INDEX_TREE: &str = "documents";
const CONTENT_TREE: &str = "blocks";
const F_DOC_ID: &str = "doc_id";
const F_BLOCK_ID: &str = "block_id";
const F_TITLE: &str = "title";
const F_ICON: &str = "icon";
const F_TYPE: &str = "block_type";
const F_CONTENT: &str = "content";
const F_REF: &str = "ref_id";
const F_CREATED: &str = "created";
const F_MODIFIED: &str = "modified";
const F_AUTHOR: &str = "author";
// 结构属性 / 文件挂载 / 标签：JSON 序列化存 LoroMap 字段
const F_PROPERTIES: &str = "properties";
const F_FILE_IDS: &str = "file_ids";
const F_TAGS: &str = "tags";

/// Loro 后端
pub struct LoroBackend {
    data_root: PathBuf,
    index_doc: Arc<Mutex<LoroDoc>>,
    content_docs: Mutex<HashMap<String, Arc<Mutex<LoroDoc>>>>,
    block_map: Mutex<HashMap<String, HashMap<String, TreeID>>>,
}

impl LoroBackend {
    /// 构造并从磁盘加载文档树索引快照（无快照则空新建）。内容文档按需加载。
    ///
    /// 快照加载失败不 panic（用空文档启动，避免单损坏文件阻塞整个内核），
    /// 但会 `warn!` 记录——静默吞错误曾导致数据无声丢失。
    pub fn new(data_root: impl AsRef<std::path::Path>) -> Self {
        let data_root = data_root.as_ref().to_path_buf();
        let index_doc = LoroDoc::new();
        index_doc.get_tree(INDEX_TREE).enable_fractional_index(0);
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
        // 冷启动后首次访问该文档：尝试从磁盘加载快照（不存在则空新建）
        if let Err(e) = persistence::load_content(&self.data_root, doc_id, &doc) {
            tracing::warn!("knowledge content[{doc_id}] 快照加载失败（用空文档启动）: {e}");
        }
        let arc = Arc::new(Mutex::new(doc));
        cache.insert(doc_id.to_string(), arc.clone());
        Ok(arc)
    }

    fn block_tid(&self, doc_id: &str, block_id: &str) -> Option<TreeID> {
        if let Some(tid) = self.block_map.lock().unwrap().get(doc_id)?.get(block_id).copied() {
            return Some(tid);
        }
        let cache = self.content_docs.lock().unwrap();
        let arc = cache.get(doc_id)?;
        let doc = arc.lock().unwrap();
        let tree = doc.get_tree(CONTENT_TREE);
        for tid in tree.nodes() {
            if let Ok(map) = tree.get_meta(tid) {
                if let Some(v) = map.get(F_BLOCK_ID) {
                    if v.into_value().ok()?.into_string().ok()?.as_ref() == block_id {
                        drop(doc);
                        drop(cache);
                        self.block_map
                            .lock()
                            .unwrap()
                            .entry(doc_id.to_string())
                            .or_default()
                            .insert(block_id.to_string(), tid);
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

    /// 在索引树按 doc_id 找节点
    fn doc_tid(&self, tree: &LoroTree, doc_id: &str) -> Option<TreeID> {
        for tid in tree.nodes() {
            if let Ok(map) = tree.get_meta(tid) {
                if let Some(v) = map.get(F_DOC_ID) {
                    if v.into_value().ok()?.into_string().ok()?.as_ref() == doc_id {
                        return Some(tid);
                    }
                }
            }
        }
        None
    }
}

// ─── 转换辅助 ──────────────────────────────────────────────────

fn str_from(map: &LoroMap, key: &str) -> Option<String> {
    map.get(key)?.into_value().ok()?.into_string().ok().map(|s| s.to_string())
}

/// JSON 字段 → 反序列化；缺失或损坏返回默认（空）。
fn json_from<T: serde::de::DeserializeOwned>(map: &LoroMap, key: &str) -> Option<T> {
    serde_json::from_str(&str_from(map, key)?).ok()
}

/// 取节点的父 id 字符串（doc_id / block_id）—— 从 LoroTree 的真实树关系读取。
/// 根 / 已删 / 不存在 → `None`。
fn parent_id_str(tree: &LoroTree, tid: TreeID, id_field: &str) -> Option<String> {
    match tree.parent(tid) {
        Some(TreeParentId::Node(parent_tid)) => {
            let map = tree.get_meta(parent_tid).ok()?;
            str_from(&map, id_field)
        }
        _ => None,
    }
}

fn doc_from_node(tree: &LoroTree, tid: TreeID) -> Option<Document> {
    let map = tree.get_meta(tid).ok()?;
    Some(Document {
        doc_id: str_from(&map, F_DOC_ID)?,
        title: str_from(&map, F_TITLE).unwrap_or_default(),
        icon: str_from(&map, F_ICON),
        file_ids: json_from(&map, F_FILE_IDS).unwrap_or_default(),
        tags: json_from(&map, F_TAGS).unwrap_or_default(),
        parent_doc_id: parent_id_str(tree, tid, F_DOC_ID),
        created: str_from(&map, F_CREATED).unwrap_or_default(),
        modified: str_from(&map, F_MODIFIED).unwrap_or_default(),
        author: str_from(&map, F_AUTHOR).unwrap_or_else(|| "system".into()),
    })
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
        parent_block_id: parent_id_str(tree, tid, F_BLOCK_ID),
        doc_id: doc_id.to_string(),
        created: str_from(&map, F_CREATED).unwrap_or_default(),
        modified: str_from(&map, F_MODIFIED).unwrap_or_default(),
        author: str_from(&map, F_AUTHOR).unwrap_or_else(|| "system".into()),
    })
}

/// 把 `Vec<String>` 序列化为 JSON 字符串（空则返回 None，跳过写入）。
fn tags_json(v: &[String]) -> Option<String> {
    if v.is_empty() {
        None
    } else {
        serde_json::to_string(v).ok()
    }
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

// ─── DocumentStore ─────────────────────────────────────────────

impl DocumentStore for LoroBackend {
    fn create_document(&self, doc: &Document) -> Result<(), StoreError> {
        let idx = self.index_doc.lock().unwrap();
        let tree = idx.get_tree(INDEX_TREE);
        let parent_tid = match &doc.parent_doc_id {
            Some(p) => Some(self.doc_tid(&tree, p).ok_or(StoreError::ParentNotFound(p.clone()))?),
            None => None,
        };
        let tid = tree.create(parent_tid).map_err(loro_err)?;
        let map = tree.get_meta(tid).map_err(loro_err)?;
        map.insert(F_DOC_ID, doc.doc_id.as_str()).map_err(loro_err)?;
        map.insert(F_TITLE, doc.title.as_str()).map_err(loro_err)?;
        if let Some(icon) = &doc.icon {
            map.insert(F_ICON, icon.as_str()).map_err(loro_err)?;
        }
        if let Some(json) = tags_json(&doc.file_ids) {
            map.insert(F_FILE_IDS, json.as_str()).map_err(loro_err)?;
        }
        if let Some(json) = tags_json(&doc.tags) {
            map.insert(F_TAGS, json.as_str()).map_err(loro_err)?;
        }
        map.insert(F_CREATED, doc.created.as_str()).map_err(loro_err)?;
        map.insert(F_MODIFIED, doc.modified.as_str()).map_err(loro_err)?;
        map.insert(F_AUTHOR, doc.author.as_str()).map_err(loro_err)?;
        idx.commit();
        Ok(())
    }

    fn get_document(&self, doc_id: &str) -> Result<Option<Document>, StoreError> {
        let idx = self.index_doc.lock().unwrap();
        let tree = idx.get_tree(INDEX_TREE);
        Ok(self.doc_tid(&tree, doc_id).and_then(|tid| doc_from_node(&tree, tid)))
    }

    fn list_children(&self, parent_doc_id: Option<&str>) -> Result<Vec<Document>, StoreError> {
        let idx = self.index_doc.lock().unwrap();
        let tree = idx.get_tree(INDEX_TREE);
        let parent_tid = match parent_doc_id {
            Some(p) => Some(self.doc_tid(&tree, p).ok_or(StoreError::ParentNotFound(p.to_string()))?),
            None => None,
        };
        let mut out = Vec::new();
        for c in tree.children(parent_tid).unwrap_or_default() {
            if let Some(d) = doc_from_node(&tree, c) {
                out.push(d);
            }
        }
        Ok(out)
    }

    fn rename_document(&self, doc_id: &str, title: &str) -> Result<(), StoreError> {
        let idx = self.index_doc.lock().unwrap();
        let tree = idx.get_tree(INDEX_TREE);
        let tid = self.doc_tid(&tree, doc_id).ok_or(StoreError::DocumentNotFound(doc_id.into()))?;
        tree.get_meta(tid).map_err(loro_err)?.insert(F_TITLE, title).map_err(loro_err)?;
        idx.commit();
        Ok(())
    }

    fn move_document(&self, doc_id: &str, new_parent: Option<&str>) -> Result<(), StoreError> {
        let idx = self.index_doc.lock().unwrap();
        let tree = idx.get_tree(INDEX_TREE);
        let tid = self.doc_tid(&tree, doc_id).ok_or(StoreError::DocumentNotFound(doc_id.into()))?;
        let new_parent_tid = match new_parent {
            Some(p) => Some(self.doc_tid(&tree, p).ok_or(StoreError::ParentNotFound(p.into()))?),
            None => None,
        };
        tree.mov(tid, new_parent_tid).map_err(loro_err)?;
        idx.commit();
        Ok(())
    }

    fn delete_document(&self, doc_id: &str) -> Result<(), StoreError> {
        let idx = self.index_doc.lock().unwrap();
        let tree = idx.get_tree(INDEX_TREE);
        let tid = self.doc_tid(&tree, doc_id).ok_or(StoreError::DocumentNotFound(doc_id.into()))?;
        tree.delete(tid).map_err(loro_err)?;
        idx.commit();
        Ok(())
    }

    fn mount_file(&self, doc_id: &str, file_id: &str) -> Result<(), StoreError> {
        self.toggle_file(doc_id, file_id, true)
    }

    fn unmount_file(&self, doc_id: &str, file_id: &str) -> Result<(), StoreError> {
        self.toggle_file(doc_id, file_id, false)
    }
}

// ─── BlockStore ────────────────────────────────────────────────

impl BlockStore for LoroBackend {
    fn create_block(&self, block: &Block) -> Result<(), StoreError> {
        let arc = self.content_doc(&block.doc_id)?;
        let doc = arc.lock().unwrap();
        let tree = doc.get_tree(CONTENT_TREE);
        let parent_tid = match &block.parent_block_id {
            Some(p) => Some(self.block_tid(&block.doc_id, p).ok_or(StoreError::ParentNotFound(p.clone()))?),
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
        Ok(self.block_tid(doc_id, block_id).and_then(|tid| block_from_node(&tree, tid, doc_id)))
    }

    fn update_block_content(&self, doc_id: &str, block_id: &str, content: &str) -> Result<(), StoreError> {
        let arc = self.content_doc(doc_id)?;
        let doc = arc.lock().unwrap();
        let tree = doc.get_tree(CONTENT_TREE);
        let tid = self.block_tid(doc_id, block_id).ok_or(StoreError::BlockNotFound(block_id.into()))?;
        tree.get_meta(tid).map_err(loro_err)?.insert(F_CONTENT, content).map_err(loro_err)?;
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
        let tid = self.block_tid(doc_id, block_id).ok_or(StoreError::BlockNotFound(block_id.into()))?;
        let map = tree.get_meta(tid).map_err(loro_err)?;
        if props.is_empty() {
            // 空属性：清除字段
            map.delete(F_PROPERTIES).map_err(loro_err)?;
        } else {
            let json = serde_json::to_string(props).map_err(|e| StoreError::Loro(e.to_string()))?;
            map.insert(F_PROPERTIES, json.as_str()).map_err(loro_err)?;
        }
        doc.commit();
        Ok(())
    }

    fn move_block(&self, doc_id: &str, block_id: &str, new_parent: Option<&str>) -> Result<(), StoreError> {
        let arc = self.content_doc(doc_id)?;
        let doc = arc.lock().unwrap();
        let tree = doc.get_tree(CONTENT_TREE);
        let tid = self.block_tid(doc_id, block_id).ok_or(StoreError::BlockNotFound(block_id.into()))?;
        let new_parent_tid = match new_parent {
            Some(p) => Some(self.block_tid(doc_id, p).ok_or(StoreError::ParentNotFound(p.into()))?),
            None => None,
        };
        tree.mov(tid, new_parent_tid).map_err(loro_err)?;
        doc.commit();
        Ok(())
    }

    fn delete_block(&self, doc_id: &str, block_id: &str) -> Result<(), StoreError> {
        let arc = self.content_doc(doc_id)?;
        let doc = arc.lock().unwrap();
        let tree = doc.get_tree(CONTENT_TREE);
        let tid = self.block_tid(doc_id, block_id).ok_or(StoreError::BlockNotFound(block_id.into()))?;
        tree.delete(tid).map_err(loro_err)?;
        doc.commit();
        Ok(())
    }

    fn list_blocks(&self, doc_id: &str) -> Result<Vec<Block>, StoreError> {
        let arc = self.content_doc(doc_id)?;
        let doc = arc.lock().unwrap();
        let tree = doc.get_tree(CONTENT_TREE);
        let mut out = Vec::new();
        for tid in tree.nodes() {
            if let Some(b) = block_from_node(&tree, tid, doc_id) {
                out.push(b);
            }
        }
        Ok(out)
    }
}

// ─── 文件挂载（file_ids 子集维护）──────────────────────────────

impl LoroBackend {
    /// 把 file_id 加入 / 移出 document 的 file_ids（JSON 数组字段）。
    fn toggle_file(&self, doc_id: &str, file_id: &str, add: bool) -> Result<(), StoreError> {
        let idx = self.index_doc.lock().unwrap();
        let tree = idx.get_tree(INDEX_TREE);
        let tid = self.doc_tid(&tree, doc_id).ok_or(StoreError::DocumentNotFound(doc_id.into()))?;
        let map = tree.get_meta(tid).map_err(loro_err)?;
        let mut file_ids: Vec<String> = json_from(&map, F_FILE_IDS).unwrap_or_default();
        let exists = file_ids.iter().any(|f| f == file_id);
        if add {
            if !exists {
                file_ids.push(file_id.to_string());
            }
        } else if exists {
            file_ids.retain(|f| f != file_id);
        }
        if let Some(json) = tags_json(&file_ids) {
            map.insert(F_FILE_IDS, json.as_str()).map_err(loro_err)?;
        } else {
            map.delete(F_FILE_IDS).map_err(loro_err)?;
        }
        idx.commit();
        Ok(())
    }
}

// ─── 同步原语（Loro 同步网关用）─────────────────────────────────

impl LoroBackend {
    /// 取 doc 句柄（`"index"` = 文档树索引；否则 = 该 doc_id 的内容 doc）。
    /// 同步网关的 WS handler 持句柄做 import/export。
    pub fn doc_handle(&self, doc_id: &str) -> Result<Arc<Mutex<LoroDoc>>, StoreError> {
        if doc_id == "index" {
            Ok(self.index_doc.clone())
        } else {
            self.content_doc(doc_id)
        }
    }

    /// 导出 doc 的全量快照（客户端冷启动拉取建立基线）。
    pub fn export_snapshot(&self, doc_id: &str) -> Result<Vec<u8>, StoreError> {
        let arc = self.doc_handle(doc_id)?;
        let doc = arc.lock().unwrap();
        doc.export(loro::ExportMode::Snapshot)
            .map_err(|e| StoreError::Loro(format!("{e:?}")))
    }

    /// 导入增量 update（客户端推来的编辑）。Loro 按 frontiers 去重，重复 import 幂等。
    pub fn import_update(&self, doc_id: &str, bytes: &[u8]) -> Result<(), StoreError> {
        let arc = self.doc_handle(doc_id)?;
        let doc = arc.lock().unwrap();
        doc.import(bytes).map_err(|e| StoreError::Loro(format!("{e:?}")))?;
        Ok(())
    }
}

impl LoroBackend {
    /// 持久化全部状态：文档树索引 + 所有已加载的内容文档（落盘 CRDT 快照）。
    ///
    /// 在锁内只做 export（纯内存），释放锁后再写盘——避免慢 IO 阻塞
    /// 其他 handler 的 content_doc() / 文档操作。
    pub fn persist_all(&self) -> Result<(), StoreError> {
        // index：锁内导出字节
        let index_bytes = {
            let idx = self.index_doc.lock().unwrap();
            idx.export(loro::ExportMode::Snapshot).map_err(|e| StoreError::Loro(format!("{e:?}")))?
        };
        // content：锁内克隆各 doc 的字节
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
        // 锁外写盘
        persistence::save_index_bytes(&self.data_root, &index_bytes)?;
        for (doc_id, bytes) in content_bytes {
            persistence::save_content_bytes(&self.data_root, &doc_id, &bytes)?;
        }
        Ok(())
    }
}
