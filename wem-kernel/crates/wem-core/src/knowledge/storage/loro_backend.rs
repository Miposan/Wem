//! Loro 后端 — 用 LoroTree 实现 [`DocumentStore`] / [`BlockStore`]
//!
//! - **文档树索引 Doc**：一棵 LoroTree `"documents"`，节点 = document（常驻）
//! - **各内容 Doc**：一棵 LoroTree `"blocks"`，节点 = block（按 doc_id 缓存）
//!
//! Loro 被封装在本文件内部，领域层（service）只依赖 trait，不直接接触 Loro API。
//! 阶段 1：叶子文本 = LoroMap string 字段；持久化/派生投影见 persistence/index。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use loro::{LoroDoc, LoroMap, LoroTree, TreeID};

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

/// Loro 后端
pub struct LoroBackend {
    data_root: PathBuf,
    index_doc: Mutex<LoroDoc>,
    content_docs: Mutex<HashMap<String, Arc<Mutex<LoroDoc>>>>,
    block_map: Mutex<HashMap<String, HashMap<String, TreeID>>>,
}

impl LoroBackend {
    /// 构造并从磁盘加载文档树索引快照（无快照则空新建）。内容文档按需加载。
    pub fn new(data_root: impl AsRef<std::path::Path>) -> Self {
        let data_root = data_root.as_ref().to_path_buf();
        let index_doc = LoroDoc::new();
        index_doc.get_tree(INDEX_TREE).enable_fractional_index(0);
        let _ = persistence::load_index(&data_root, &index_doc);
        Self {
            data_root,
            index_doc: Mutex::new(index_doc),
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
        let _ = persistence::load_content(&self.data_root, doc_id, &doc);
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

fn doc_from_node(tree: &LoroTree, tid: TreeID, parent: Option<String>) -> Option<Document> {
    let map = tree.get_meta(tid).ok()?;
    Some(Document {
        doc_id: str_from(&map, F_DOC_ID)?,
        title: str_from(&map, F_TITLE).unwrap_or_default(),
        icon: str_from(&map, F_ICON),
        file_ids: Vec::new(),
        tags: Vec::new(),
        parent_doc_id: parent,
        created: str_from(&map, F_CREATED).unwrap_or_default(),
        modified: str_from(&map, F_MODIFIED).unwrap_or_default(),
        author: str_from(&map, F_AUTHOR).unwrap_or_else(|| "system".into()),
    })
}

fn block_type_from_str(s: &str) -> BlockType {
    serde_json::from_str(&format!("\"{s}\"")).unwrap_or(BlockType::Paragraph)
}

fn block_from_node(tree: &LoroTree, tid: TreeID, doc_id: &str, parent: Option<String>) -> Option<Block> {
    let map = tree.get_meta(tid).ok()?;
    Some(Block {
        block_id: str_from(&map, F_BLOCK_ID)?,
        block_type: block_type_from_str(&str_from(&map, F_TYPE).unwrap_or_else(|| "paragraph".into())),
        properties: BlockProperties::new(),
        content: str_from(&map, F_CONTENT),
        ref_id: str_from(&map, F_REF),
        parent_block_id: parent,
        doc_id: doc_id.to_string(),
        created: str_from(&map, F_CREATED).unwrap_or_default(),
        modified: str_from(&map, F_MODIFIED).unwrap_or_default(),
        author: str_from(&map, F_AUTHOR).unwrap_or_else(|| "system".into()),
    })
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
        map.insert(F_CREATED, doc.created.as_str()).map_err(loro_err)?;
        map.insert(F_MODIFIED, doc.modified.as_str()).map_err(loro_err)?;
        map.insert(F_AUTHOR, doc.author.as_str()).map_err(loro_err)?;
        idx.commit();
        Ok(())
    }

    fn get_document(&self, doc_id: &str) -> Result<Option<Document>, StoreError> {
        let idx = self.index_doc.lock().unwrap();
        let tree = idx.get_tree(INDEX_TREE);
        Ok(self.doc_tid(&tree, doc_id).and_then(|tid| doc_from_node(&tree, tid, None)))
    }

    fn list_children(&self, parent_doc_id: Option<&str>) -> Result<Vec<Document>, StoreError> {
        let idx = self.index_doc.lock().unwrap();
        let tree = idx.get_tree(INDEX_TREE);
        let parent_tid = match parent_doc_id {
            Some(p) => Some(self.doc_tid(&tree, p).ok_or(StoreError::ParentNotFound(p.to_string()))?),
            None => None,
        };
        let parent_str = parent_doc_id.map(String::from);
        let mut out = Vec::new();
        for c in tree.children(parent_tid).unwrap_or_default() {
            if let Some(d) = doc_from_node(&tree, c, parent_str.clone()) {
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

    fn mount_file(&self, _doc_id: &str, _file_id: &str) -> Result<(), StoreError> {
        // file_ids（LoroList 子容器）— 阶段 1 待补
        Ok(())
    }

    fn unmount_file(&self, _doc_id: &str, _file_id: &str) -> Result<(), StoreError> {
        Ok(())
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
        Ok(self.block_tid(doc_id, block_id).and_then(|tid| block_from_node(&tree, tid, doc_id, None)))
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

    fn update_block_properties(&self, _doc_id: &str, _block_id: &str, _props: &BlockProperties) -> Result<(), StoreError> {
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
            if let Some(b) = block_from_node(&tree, tid, doc_id, None) {
                out.push(b);
            }
        }
        Ok(out)
    }
}

impl LoroBackend {
    /// 持久化全部状态：文档树索引 + 所有已加载的内容文档（落盘 CRDT 快照）。
    ///
    /// 由 main 的后台任务定期调用。CRDT 快照用于冷启动 + 离线兜底；
    /// 实时多端同步未来走 Loro subscribe（WS 推送 update）。
    pub fn persist_all(&self) -> Result<(), StoreError> {
        {
            let idx = self.index_doc.lock().unwrap();
            persistence::save_index(&self.data_root, &idx)?;
        }
        let cache = self.content_docs.lock().unwrap();
        for (doc_id, arc) in cache.iter() {
            let doc = arc.lock().unwrap();
            persistence::save_content(&self.data_root, doc_id, &doc)?;
        }
        Ok(())
    }
}
