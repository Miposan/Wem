//! documents.* / blocks.* / assets.* 的处理：解参数，调空间或索引，交结果。
//!
//! 这里没有业务规则。树合不合法、位置找不找得到、版本新不新，都是空间和块操作的事，
//! 它们报的错由 AppError 翻译成错误码。
//!
//! 一篇文档是一棵块树。打开它拿整棵树。每个改动做完，把新的树和新的版本号一起交回来，
//! 调用方不用自己算改动落在了哪里。
//!
//! 查反链、搜正文只碰索引，取块只碰索引和包，都不占空间的锁：一个正在改文档的人
//! 不该挡住别人看反链和预览。
//!
//! 改动的请求都可以带 version，是调用方读到的版本。带了，而文档此后被别人改过，
//! 请求就被拒绝。人的操作按锚点生效，不带它；AI 的操作应该带。

use serde::Deserialize;
use serde_json::{Value, json};
use wem_knowledge::index::{DocEntry, RefKind};
use wem_knowledge::ops::{self, OpError};
use wem_protocol::knowledge::{
    AssetsPutParams, BlockChange, BlockNode, BlocksLookupParams, BlocksLookupResult,
    BlocksRefsParams, BlocksRefsResult, DocTree, DocumentSummary, Position, SearchHit,
};
use wem_protocol::rpc::methods as m;

use super::handler::{decode, decode_base64, to_value};
use crate::error::AppError;
use crate::knowledge::{Knowledge, KnowledgeEvent};

// ─── 参数 ────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct DocParams {
    doc_id: String,
}

#[derive(Deserialize)]
struct CreateDocumentParams {
    title: String,
    /// 放进哪个文件夹，相对空间根。不给就是根。
    #[serde(default)]
    folder: String,
}

#[derive(Deserialize)]
struct RenameDocumentParams {
    doc_id: String,
    title: String,
    #[serde(default)]
    version: Option<String>,
}

#[derive(Deserialize)]
struct MoveDocumentParams {
    doc_id: String,
    folder: String,
    #[serde(default)]
    version: Option<String>,
}

#[derive(Deserialize)]
struct DeleteDocumentParams {
    doc_id: String,
    #[serde(default)]
    version: Option<String>,
}

#[derive(Deserialize)]
struct InsertBlockParams {
    doc_id: String,
    #[serde(default)]
    version: Option<String>,
    block: BlockNode,
    /// 放到哪里。不给就是文档根的末尾。
    #[serde(default)]
    at: Position,
}

#[derive(Deserialize)]
struct UpdateBlockParams {
    doc_id: String,
    block_id: String,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    change: BlockChange,
}

#[derive(Deserialize)]
struct MoveBlockParams {
    doc_id: String,
    block_id: String,
    #[serde(default)]
    version: Option<String>,
    to: Position,
}

#[derive(Deserialize)]
struct DeleteBlockParams {
    doc_id: String,
    block_id: String,
    #[serde(default)]
    version: Option<String>,
}

/// 全文搜索默认返回的条数上限
const DEFAULT_SEARCH_LIMIT: usize = 50;

#[derive(Deserialize)]
struct SearchParams {
    query: String,
    /// 只搜这一篇。不给就搜整个空间。
    doc_id: Option<String>,
    /// 最多回几条。默认 DEFAULT_SEARCH_LIMIT。
    limit: Option<usize>,
}

// ─── documents ───────────────────────────────────────────────────

/// documents.<method> 的处理。
pub(super) fn handle_document(
    method: &str,
    params: &Value,
    knowledge: &Knowledge,
) -> Result<Value, AppError> {
    match method {
        m::DOCUMENTS_LIST => {
            let documents: Vec<DocumentSummary> =
                knowledge.index().docs()?.into_iter().map(summary).collect();
            to_value(json!({ "documents": documents }))
        }
        m::DOCUMENTS_GET => {
            let p: DocParams = decode(params)?;
            to_value(knowledge.with_space(|space| space.open(&p.doc_id))?)
        }
        m::DOCUMENTS_CREATE => {
            let p: CreateDocumentParams = decode(params)?;
            let opened = knowledge.with_space(|space| space.create(&p.folder, &p.title))?;
            knowledge.announce(KnowledgeEvent::Changed(opened.document.id.clone()));
            to_value(opened)
        }
        m::DOCUMENTS_RENAME => {
            let p: RenameDocumentParams = decode(params)?;
            let opened = knowledge
                .with_space(|space| space.rename(&p.doc_id, p.version.as_deref(), &p.title))?;
            knowledge.announce(KnowledgeEvent::Changed(p.doc_id));
            to_value(opened)
        }
        m::DOCUMENTS_MOVE => {
            let p: MoveDocumentParams = decode(params)?;
            let opened = knowledge
                .with_space(|space| space.move_to(&p.doc_id, p.version.as_deref(), &p.folder))?;
            knowledge.announce(KnowledgeEvent::Changed(p.doc_id));
            to_value(opened)
        }
        m::DOCUMENTS_DELETE => {
            let p: DeleteDocumentParams = decode(params)?;
            knowledge.with_space(|space| space.delete(&p.doc_id, p.version.as_deref()))?;
            knowledge.announce(KnowledgeEvent::Deleted(p.doc_id));
            to_value(json!({ "ok": true }))
        }
        _ => Err(AppError::MethodNotFound(format!("未知 method: {method}"))),
    }
}

// ─── blocks ──────────────────────────────────────────────────────

/// blocks.<method> 的处理。
pub(super) fn handle_block(
    method: &str,
    params: &Value,
    knowledge: &Knowledge,
) -> Result<Value, AppError> {
    match method {
        m::BLOCKS_INSERT => {
            let p: InsertBlockParams = decode(params)?;
            let doc_id = p.doc_id;
            change(knowledge, &doc_id, p.version.as_deref(), |tree| {
                ops::insert(tree, p.at, p.block)
            })
        }
        m::BLOCKS_UPDATE => {
            let p: UpdateBlockParams = decode(params)?;
            change(knowledge, &p.doc_id, p.version.as_deref(), |tree| {
                ops::update(tree, &p.block_id, p.change)
            })
        }
        m::BLOCKS_MOVE => {
            let p: MoveBlockParams = decode(params)?;
            change(knowledge, &p.doc_id, p.version.as_deref(), |tree| {
                ops::r#move(tree, &p.block_id, p.to)
            })
        }
        m::BLOCKS_DELETE => {
            let p: DeleteBlockParams = decode(params)?;
            change(knowledge, &p.doc_id, p.version.as_deref(), |tree| {
                ops::delete(tree, &p.block_id)
            })
        }
        m::BLOCKS_SEARCH => {
            let p: SearchParams = decode(params)?;
            let limit = p.limit.unwrap_or(DEFAULT_SEARCH_LIMIT);
            let hits: Vec<SearchHit> =
                knowledge
                    .index()
                    .search(&p.query, p.doc_id.as_deref(), limit)?;
            to_value(json!({ "hits": hits }))
        }
        m::BLOCKS_REFS => {
            let p: BlocksRefsParams = decode(params)?;
            // 按块查和按文档查二选一
            let (target, kind) = match (p.block_id, p.doc_id) {
                (Some(block_id), None) => (block_id, RefKind::Block),
                (None, Some(doc_id)) => (doc_id, RefKind::Doc),
                _ => {
                    return Err(AppError::BadRequest(
                        "block_id 和 doc_id 要给且只给一个".to_string(),
                    ));
                }
            };
            to_value(BlocksRefsResult {
                refs: knowledge.index().refs_to(&target, kind)?,
            })
        }
        m::BLOCKS_LOOKUP => {
            let p: BlocksLookupParams = decode(params)?;
            to_value(BlocksLookupResult {
                blocks: knowledge.space().lookup(&p.block_ids)?,
            })
        }
        _ => Err(AppError::MethodNotFound(format!("未知 method: {method}"))),
    }
}

// ─── assets ──────────────────────────────────────────────────────

/// assets.<method> 的处理。
pub(super) fn handle_asset(
    method: &str,
    params: &Value,
    knowledge: &Knowledge,
) -> Result<Value, AppError> {
    match method {
        m::ASSETS_PUT => {
            let p: AssetsPutParams = decode(params)?;
            let bytes = decode_base64(&p.data)
                .map_err(|error| AppError::BadRequest(format!("data 解不开 base64: {error}")))?;
            let put = knowledge.with_space(|space| {
                space.put_asset(&p.doc_id, p.version.as_deref(), bytes, p.mime.as_deref())
            })?;
            knowledge.announce(KnowledgeEvent::Changed(p.doc_id));
            to_value(put)
        }
        _ => Err(AppError::MethodNotFound(format!("未知 method: {method}"))),
    }
}

// ─── 辅助 ────────────────────────────────────────────────────────

/// 在一篇文档上做一个块操作，把改完的树交回去，再告诉所有连接这篇文档变了。
fn change(
    knowledge: &Knowledge,
    doc_id: &str,
    version: Option<&str>,
    operation: impl FnOnce(&mut DocTree) -> Result<(), OpError>,
) -> Result<Value, AppError> {
    let opened = knowledge.with_space(|space| space.edit(doc_id, version, operation))?;
    knowledge.announce(KnowledgeEvent::Changed(doc_id.to_string()));
    to_value(opened)
}

/// 索引里的一行，变成列表里的一篇。文件夹是路径去掉文件名那一段。
fn summary(doc: DocEntry) -> DocumentSummary {
    let folder = doc
        .path
        .rsplit_once('/')
        .map(|(folder, _)| folder)
        .unwrap_or_default();
    DocumentSummary {
        doc_id: doc.doc_id,
        title: doc.title,
        folder: folder.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    use base64::Engine;
    use wem_knowledge::index::IndexStore;
    use wem_knowledge::wemd::Package;

    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";

    /// 一个建在临时目录里的知识库。先声明它、后声明目录的，目录才能在监听停了之后删掉。
    fn knowledge(root: &Path) -> Arc<Knowledge> {
        Knowledge::open(
            root,
            IndexStore::open(wem_agent::repo::init_memory_db()).unwrap(),
        )
        .unwrap()
    }

    fn call(method: &str, params: Value, knowledge: &Knowledge) -> Result<Value, AppError> {
        if method.starts_with(m::BLOCKS_PREFIX) {
            handle_block(method, &params, knowledge)
        } else if method.starts_with(m::ASSETS_PREFIX) {
            handle_asset(method, &params, knowledge)
        } else {
            handle_document(method, &params, knowledge)
        }
    }

    fn create(knowledge: &Knowledge, title: &str) -> Value {
        call(m::DOCUMENTS_CREATE, json!({ "title": title }), knowledge).unwrap()
    }

    fn insert(knowledge: &Knowledge, doc: &Value, block: Value, at: Value) -> Value {
        call(
            m::BLOCKS_INSERT,
            json!({ "doc_id": doc["document"]["id"], "block": block, "at": at }),
            knowledge,
        )
        .unwrap()
    }

    fn paragraph(id: &str, content: &str) -> Value {
        json!({ "id": id, "type": "paragraph", "content": content })
    }

    /// 顶层块的 ID，按顺序
    fn top(doc: &Value) -> Vec<String> {
        doc["document"]["children"]
            .as_array()
            .unwrap()
            .iter()
            .map(|block| block["id"].as_str().unwrap().to_string())
            .collect()
    }

    #[tokio::test]
    async fn a_new_document_can_be_opened_and_listed() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = knowledge(root.path());

        let created = create(&knowledge, "第一篇");
        assert_eq!(created["document"]["title"], "第一篇");
        assert_eq!(created["document"]["children"], json!([]));
        assert!(created["version"].as_str().is_some_and(|v| !v.is_empty()));
        assert!(root.path().join("第一篇.wemd").exists(), "文件名用标题");

        let doc_id = created["document"]["id"].as_str().unwrap();
        let opened = call(m::DOCUMENTS_GET, json!({ "doc_id": doc_id }), &knowledge).unwrap();
        assert_eq!(opened, created, "打开拿到的就是刚建的那一版");

        let listed = call(m::DOCUMENTS_LIST, json!({}), &knowledge).unwrap();
        assert_eq!(
            listed["documents"],
            json!([{ "doc_id": doc_id, "title": "第一篇", "folder": "" }])
        );
    }

    #[tokio::test]
    async fn blocks_are_inserted_by_position_and_the_new_tree_comes_back() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = knowledge(root.path());
        let doc = create(&knowledge, "笔记");

        let one = insert(&knowledge, &doc, paragraph("p1", "一"), json!({}));
        assert_eq!(top(&one), ["p1"]);
        let two = insert(
            &knowledge,
            &doc,
            paragraph("p2", "二"),
            json!({ "after": "p1" }),
        );
        assert_eq!(top(&two), ["p1", "p2"]);
        let with_list = insert(
            &knowledge,
            &doc,
            json!({ "id": "l1", "type": "list" }),
            json!({}),
        );
        assert_eq!(top(&with_list), ["p1", "p2", "l1"]);
        // 排进列表里，成为它的第一个孩子
        let nested = insert(
            &knowledge,
            &doc,
            json!({ "id": "i1", "type": "list_item", "content": "项" }),
            json!({ "parent": "l1" }),
        );
        assert_eq!(nested["document"]["children"][2]["children"][0]["id"], "i1");
        assert_ne!(nested["version"], with_list["version"], "每改一次版本都变");

        let doc_id = doc["document"]["id"].as_str().unwrap();
        assert_eq!(
            call(m::DOCUMENTS_GET, json!({ "doc_id": doc_id }), &knowledge).unwrap(),
            nested,
            "再打开拿到的就是最后一次改动之后的树"
        );
    }

    #[tokio::test]
    async fn a_block_can_be_updated_moved_and_deleted() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = knowledge(root.path());
        let doc = create(&knowledge, "笔记");
        let doc_id = doc["document"]["id"].as_str().unwrap();
        insert(
            &knowledge,
            &doc,
            json!({ "id": "h1", "type": "heading", "content": "标题", "props": { "level": 2 } }),
            json!({}),
        );
        let with_p = insert(&knowledge, &doc, paragraph("p1", "正文"), json!({}));

        // 改属性
        let level = call(
            m::BLOCKS_UPDATE,
            json!({ "doc_id": doc_id, "block_id": "h1", "change": { "set_props": { "level": 3 } } }),
            &knowledge,
        )
        .unwrap();
        assert_eq!(level["document"]["children"][0]["props"]["level"], 3);
        // 给 null 是清掉正文
        let cleared = call(
            m::BLOCKS_UPDATE,
            json!({ "doc_id": doc_id, "block_id": "p1", "change": { "content": null } }),
            &knowledge,
        )
        .unwrap();
        assert!(cleared["document"]["children"][1].get("content").is_none());
        // 挪到标题前面
        let moved = call(
            m::BLOCKS_MOVE,
            json!({ "doc_id": doc_id, "block_id": "p1", "to": { "before": "h1" } }),
            &knowledge,
        )
        .unwrap();
        assert_eq!(top(&moved), ["p1", "h1"]);
        // 删掉
        let deleted = call(
            m::BLOCKS_DELETE,
            json!({ "doc_id": doc_id, "block_id": "p1" }),
            &knowledge,
        )
        .unwrap();
        assert_eq!(top(&deleted), ["h1"]);
        assert_ne!(with_p["version"], deleted["version"]);
    }

    #[tokio::test]
    async fn search_returns_hits_with_their_text() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = knowledge(root.path());
        let one = create(&knowledge, "甲");
        let two = create(&knowledge, "乙");
        insert(
            &knowledge,
            &one,
            paragraph("p1", "工具系统的笔记"),
            json!({}),
        );
        insert(&knowledge, &two, paragraph("p2", "别的内容"), json!({}));
        let one_id = one["document"]["id"].as_str().unwrap();

        let hits = call(m::BLOCKS_SEARCH, json!({ "query": "工具" }), &knowledge).unwrap();
        assert_eq!(
            hits["hits"],
            json!([{ "doc_id": one_id, "block_id": "p1", "body": "工具系统的笔记" }])
        );
        let none = call(
            m::BLOCKS_SEARCH,
            json!({ "query": "工具", "doc_id": two["document"]["id"] }),
            &knowledge,
        )
        .unwrap();
        assert_eq!(none["hits"], json!([]), "可以只搜一篇");
    }

    #[tokio::test]
    async fn a_stale_version_is_refused_and_nothing_changes() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = knowledge(root.path());
        let doc = create(&knowledge, "笔记");
        let doc_id = doc["document"]["id"].as_str().unwrap();
        let first = doc["version"].as_str().unwrap();

        let second = insert(&knowledge, &doc, paragraph("p1", "一"), json!({}));
        // 还拿着第一版的版本号来改：拒绝
        let error = call(
            m::BLOCKS_INSERT,
            json!({
                "doc_id": doc_id,
                "version": first,
                "block": paragraph("p2", "二"),
            }),
            &knowledge,
        )
        .unwrap_err();
        assert!(matches!(error, AppError::VersionConflict(_)), "{error}");
        assert_eq!(
            call(m::DOCUMENTS_GET, json!({ "doc_id": doc_id }), &knowledge).unwrap(),
            second,
            "被拒绝的改动没有落下"
        );
    }

    #[tokio::test]
    async fn an_asset_can_be_put_into_a_document_and_read_back() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = knowledge(root.path());
        let doc = create(&knowledge, "笔记");
        let doc_id = doc["document"]["id"].as_str().unwrap();
        let mut events = knowledge.subscribe();

        let data = base64::engine::general_purpose::STANDARD.encode(PNG);
        let put = call(
            m::ASSETS_PUT,
            json!({ "doc_id": doc_id, "mime": "image/png", "data": data }),
            &knowledge,
        )
        .unwrap();
        let asset_id = put["asset_id"].as_str().unwrap();
        assert_eq!(asset_id.len(), 32);
        assert!(
            asset_id
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        );
        assert_eq!(put["snapshot"], doc, "正文没动，交回的还是这一版");
        assert!(matches!(
            events.try_recv().unwrap(),
            KnowledgeEvent::Changed(id) if id == doc_id
        ));

        let asset = knowledge.space().asset(doc_id, asset_id).unwrap();
        assert_eq!(asset.bytes, PNG);
        assert_eq!(asset.mime(), "image/png");

        // 同一份内容再放一次，还是同一个 ID
        let again = call(
            m::ASSETS_PUT,
            json!({ "doc_id": doc_id, "data": data }),
            &knowledge,
        )
        .unwrap();
        assert_eq!(again["asset_id"], put["asset_id"]);

        let bad = call(
            m::ASSETS_PUT,
            json!({ "doc_id": doc_id, "data": "***" }),
            &knowledge,
        )
        .unwrap_err();
        assert!(matches!(bad, AppError::BadRequest(_)), "{bad}");
    }

    #[tokio::test]
    async fn backlinks_come_back_with_the_text_and_title_of_the_referrer() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = knowledge(root.path());
        let one = create(&knowledge, "甲");
        let two = create(&knowledge, "乙");
        let one_id = one["document"]["id"].as_str().unwrap();
        let two_id = two["document"]["id"].as_str().unwrap();
        insert(
            &knowledge,
            &one,
            json!({ "id": "h1", "type": "heading", "content": "标题", "props": { "level": 1 } }),
            json!({}),
        );
        let own = format!("自己也提到 [这一段](wem://block/h1) 和 [本篇](wem://doc/{one_id})");
        insert(&knowledge, &one, paragraph("p0", &own), json!({}));
        let seen = "见 [这一段](wem://block/h1)，还有 [外链](https://example.com)";
        insert(&knowledge, &two, paragraph("p1", seen), json!({}));
        insert(
            &knowledge,
            &two,
            json!({ "id": "e1", "type": "embed", "ref": "h1" }),
            json!({}),
        );
        insert(
            &knowledge,
            &two,
            json!({ "id": "r1", "type": "document_ref", "ref": one_id }),
            json!({}),
        );

        // 按块查：文本块的正文跟着交回，embed 块没有正文
        let by_block = call(m::BLOCKS_REFS, json!({ "block_id": "h1" }), &knowledge).unwrap();
        assert_eq!(
            by_block["refs"],
            json!([
                { "block_id": "p0", "doc_id": one_id, "doc_title": "甲", "body": own },
                { "block_id": "p1", "doc_id": two_id, "doc_title": "乙", "body": seen },
                { "block_id": "e1", "doc_id": two_id, "doc_title": "乙", "body": "" },
            ])
        );
        // 按文档查：指向文档本身的（r1、p0）和指向它的块的（p0、p1、e1），p0 只算一条
        let by_doc = call(m::BLOCKS_REFS, json!({ "doc_id": one_id }), &knowledge).unwrap();
        let ids: Vec<&str> = by_doc["refs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["block_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["p0", "p1", "e1", "r1"]);
        let none = call(m::BLOCKS_REFS, json!({ "block_id": "nope" }), &knowledge).unwrap();
        assert_eq!(none["refs"], json!([]));

        for wrong in [json!({}), json!({ "block_id": "h1", "doc_id": one_id })] {
            let error = call(m::BLOCKS_REFS, wrong, &knowledge).unwrap_err();
            assert!(matches!(error, AppError::BadRequest(_)), "{error}");
        }
    }

    #[tokio::test]
    async fn lookup_returns_whole_blocks_and_nulls_for_the_missing() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = knowledge(root.path());
        let one = create(&knowledge, "甲");
        let two = create(&knowledge, "乙");
        insert(
            &knowledge,
            &one,
            json!({ "id": "l1", "type": "list", "children": [
                { "id": "i1", "type": "list_item", "content": "项" }
            ] }),
            json!({}),
        );
        insert(&knowledge, &two, paragraph("p1", "正文"), json!({}));
        let one_id = one["document"]["id"].as_str().unwrap();
        let two_id = two["document"]["id"].as_str().unwrap();

        let looked = call(
            m::BLOCKS_LOOKUP,
            json!({ "block_ids": ["l1", "p1", "nope"] }),
            &knowledge,
        )
        .unwrap();
        assert_eq!(
            looked["blocks"],
            json!([
                {
                    "block_id": "l1", "doc_id": one_id, "doc_title": "甲",
                    "block": { "id": "l1", "type": "list", "props": {}, "children": [
                        { "id": "i1", "type": "list_item", "content": "项", "props": {}, "children": [] }
                    ] }
                },
                {
                    "block_id": "p1", "doc_id": two_id, "doc_title": "乙",
                    "block": { "id": "p1", "type": "paragraph", "content": "正文", "props": {}, "children": [] }
                },
                { "block_id": "nope", "doc_id": null, "doc_title": null, "block": null },
            ]),
            "块连子块一起交回，找不到的三样都是 null"
        );
    }

    #[tokio::test]
    async fn errors_say_what_was_wrong() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = knowledge(root.path());
        let doc = create(&knowledge, "笔记");
        let doc_id = doc["document"]["id"].as_str().unwrap();

        let unknown = call(
            m::DOCUMENTS_GET,
            json!({ "doc_id": "没有这篇" }),
            &knowledge,
        )
        .unwrap_err();
        assert!(matches!(unknown, AppError::NotFound(_)), "{unknown}");

        let no_anchor = call(
            m::BLOCKS_INSERT,
            json!({ "doc_id": doc_id, "block": paragraph("p1", "一"), "at": { "after": "没有这个块" } }),
            &knowledge,
        )
        .unwrap_err();
        assert!(matches!(no_anchor, AppError::BadRequest(_)), "{no_anchor}");

        // 段落不能装子块
        let bad_nesting = call(
            m::BLOCKS_INSERT,
            json!({ "doc_id": doc_id, "block": { "id": "p1", "type": "paragraph", "children": [paragraph("p2", "二")] } }),
            &knowledge,
        )
        .unwrap_err();
        assert!(
            matches!(bad_nesting, AppError::BadRequest(_)),
            "{bad_nesting}"
        );
        assert_eq!(
            call(m::DOCUMENTS_GET, json!({ "doc_id": doc_id }), &knowledge).unwrap(),
            doc,
            "不合法的改动没有落下"
        );

        let bad_folder = call(
            m::DOCUMENTS_CREATE,
            json!({ "title": "甲", "folder": ".." }),
            &knowledge,
        )
        .unwrap_err();
        assert!(
            matches!(bad_folder, AppError::BadRequest(_)),
            "{bad_folder}"
        );

        let unknown_method = call("documents.nothing", json!({}), &knowledge).unwrap_err();
        assert!(
            matches!(unknown_method, AppError::MethodNotFound(_)),
            "{unknown_method}"
        );
    }

    #[tokio::test]
    async fn every_change_is_announced() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = knowledge(root.path());
        let mut events = knowledge.subscribe();

        let doc = create(&knowledge, "甲");
        let doc_id = doc["document"]["id"].as_str().unwrap();
        call(
            m::DOCUMENTS_RENAME,
            json!({ "doc_id": doc_id, "title": "乙" }),
            &knowledge,
        )
        .unwrap();
        call(
            m::DOCUMENTS_MOVE,
            json!({ "doc_id": doc_id, "folder": "资料" }),
            &knowledge,
        )
        .unwrap();
        insert(&knowledge, &doc, paragraph("p1", "一"), json!({}));
        call(m::DOCUMENTS_DELETE, json!({ "doc_id": doc_id }), &knowledge).unwrap();

        let mut announced = Vec::new();
        while let Ok(event) = events.try_recv() {
            announced.push(event);
        }
        let changed = announced
            .iter()
            .filter(|event| matches!(event, KnowledgeEvent::Changed(_)))
            .count();
        assert_eq!(changed, 4, "新建、改名、换文件夹、插入各一条");
        assert_eq!(
            announced.last(),
            Some(&KnowledgeEvent::Deleted(doc_id.to_string()))
        );
    }

    #[tokio::test]
    async fn a_file_changed_on_disk_is_picked_up_by_a_rescan() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = knowledge(root.path());
        let doc = create(&knowledge, "原来的标题");
        let doc_id = doc["document"]["id"].as_str().unwrap();
        let mut events = knowledge.subscribe();

        // 别的工具直接改了磁盘上的文件
        let path = root.path().join("原来的标题.wemd");
        let mut package = Package::open(&path).unwrap();
        package.doc.title = "在磁盘上改过的标题".to_string();
        package.save(&path).unwrap();

        knowledge.rescan();
        let opened = call(m::DOCUMENTS_GET, json!({ "doc_id": doc_id }), &knowledge).unwrap();
        assert_eq!(opened["document"]["title"], "在磁盘上改过的标题");
        assert!(matches!(
            events.try_recv().unwrap(),
            KnowledgeEvent::Changed(_)
        ));
    }

    #[tokio::test]
    async fn the_watcher_reports_an_external_change_within_a_second() {
        let root = tempfile::tempdir().unwrap();
        let knowledge = knowledge(root.path());
        let doc = create(&knowledge, "原来的标题");
        let mut events = knowledge.subscribe();
        // 等监听把刚才自己建文件的事件消化掉
        tokio::time::sleep(Duration::from_millis(600)).await;
        while events.try_recv().is_ok() {}

        let path = root.path().join("原来的标题.wemd");
        let mut package = Package::open(&path).unwrap();
        package.doc.title = "在磁盘上改过的标题，长了一些".to_string();
        package.save(&path).unwrap();

        let event = tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("五秒内应该收到变更通知");
        assert!(matches!(event, Ok(KnowledgeEvent::Changed(_))), "{event:?}");
        let _ = doc;
    }
}
