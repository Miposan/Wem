//! blocks.*：一篇文档的块树——插入、修改、移动、删除，以及反链、搜索、取块。
//!
//! 查反链、搜正文、取块只读不占锁：一个正在改文档的人不该挡住别人看反链和预览。
//! 改的请求都可以带 version（调用方读到的版本），带了这个版本已经旧了就拒绝。

use serde::Deserialize;
use serde_json::Value;

use wem_protocol::wire::knowledge::{
    BlockChange, BlockNode, BlockSearch, BlocksLookupParams, BlocksLookupResult, BlocksRefsParams,
    BlocksRefsResult, Position,
};

use crate::api::error::AppError;
use crate::api::wire::reply::{decode, to_value};
use crate::api::wire::{inbound, projection};
use crate::knowledge::Knowledge;

#[derive(Deserialize)]
struct InsertBlockParams {
    workspace: String,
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
    workspace: String,
    doc_id: String,
    block_id: String,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    change: BlockChange,
}

#[derive(Deserialize)]
struct MoveBlockParams {
    workspace: String,
    doc_id: String,
    block_id: String,
    #[serde(default)]
    version: Option<String>,
    to: Position,
}

#[derive(Deserialize)]
struct DeleteBlockParams {
    workspace: String,
    doc_id: String,
    block_id: String,
    #[serde(default)]
    version: Option<String>,
}

#[derive(Deserialize)]
struct SearchParams {
    workspace: String,
    query: String,
    /// 只搜这一篇。不给就搜整个工作空间。
    doc_id: Option<String>,
    /// 最多回几条。不给用知识库那边的默认值。
    limit: Option<usize>,
}

/// blocks.insert：在文档里插一个块
pub(crate) fn insert(params: &Value, knowledge: &Knowledge) -> Result<Value, AppError> {
    let p: InsertBlockParams = decode(params)?;
    to_value(projection::document_snapshot_view(knowledge.insert_block(
        &p.workspace,
        &p.doc_id,
        p.version.as_deref(),
        inbound::position(p.at),
        inbound::block_node(p.block),
    )?))
}

/// blocks.update：改一个块的内容或属性
pub(crate) fn update(params: &Value, knowledge: &Knowledge) -> Result<Value, AppError> {
    let p: UpdateBlockParams = decode(params)?;
    to_value(projection::document_snapshot_view(knowledge.update_block(
        &p.workspace,
        &p.doc_id,
        p.version.as_deref(),
        &p.block_id,
        inbound::block_change(p.change),
    )?))
}

/// blocks.move：把一个块挪到另一个位置
pub(crate) fn r#move(params: &Value, knowledge: &Knowledge) -> Result<Value, AppError> {
    let p: MoveBlockParams = decode(params)?;
    to_value(projection::document_snapshot_view(knowledge.move_block(
        &p.workspace,
        &p.doc_id,
        p.version.as_deref(),
        &p.block_id,
        inbound::position(p.to),
    )?))
}

/// blocks.delete：删掉一个块
pub(crate) fn delete(params: &Value, knowledge: &Knowledge) -> Result<Value, AppError> {
    let p: DeleteBlockParams = decode(params)?;
    to_value(projection::document_snapshot_view(knowledge.delete_block(
        &p.workspace,
        &p.doc_id,
        p.version.as_deref(),
        &p.block_id,
    )?))
}

/// blocks.search：搜正文（只碰索引，不等改文档的锁）
pub(crate) fn search(params: &Value, knowledge: &Knowledge) -> Result<Value, AppError> {
    let p: SearchParams = decode(params)?;
    let hits = knowledge.search_blocks(&p.workspace, &p.query, p.doc_id.as_deref(), p.limit)?;
    to_value(BlockSearch {
        hits: hits.into_iter().map(projection::search_hit_view).collect(),
    })
}

/// blocks.refs：谁引用了这个块或这篇文档（按块查和按文档查二选一）
pub(crate) fn refs(params: &Value, knowledge: &Knowledge) -> Result<Value, AppError> {
    let p: BlocksRefsParams = decode(params)?;
    let refs = match (p.block_id, p.doc_id) {
        (Some(block_id), None) => knowledge.refs_to_block(&p.workspace, &block_id)?,
        (None, Some(doc_id)) => knowledge.refs_to_doc(&p.workspace, &doc_id)?,
        _ => {
            return Err(AppError::BadRequest(
                "block_id 和 doc_id 要给且只给一个".to_string(),
            ));
        }
    };
    to_value(BlocksRefsResult {
        refs: refs.into_iter().map(projection::backlink_view).collect(),
    })
}

/// blocks.lookup：按块 ID 取块本身，连子块一起
pub(crate) fn lookup(params: &Value, knowledge: &Knowledge) -> Result<Value, AppError> {
    let p: BlocksLookupParams = decode(params)?;
    to_value(BlocksLookupResult {
        blocks: knowledge
            .lookup_blocks(&p.workspace, &p.block_ids)?
            .into_iter()
            .map(projection::block_lookup_view)
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::api::methods::documents;
    use crate::tests::{Fixture, insert_block, new_document, paragraph, top};

    #[tokio::test]
    async fn blocks_are_inserted_by_position_and_the_new_tree_comes_back() {
        let root = tempfile::tempdir().unwrap();
        let fixture = Fixture::new(root.path());
        let doc = new_document(&fixture, "笔记");

        let one = insert_block(&fixture, &doc, paragraph("p1", "一"), json!({}));
        assert_eq!(top(&one), ["p1"]);
        let two = insert_block(
            &fixture,
            &doc,
            paragraph("p2", "二"),
            json!({ "after": "p1" }),
        );
        assert_eq!(top(&two), ["p1", "p2"]);
        let with_list = insert_block(
            &fixture,
            &doc,
            json!({ "id": "l1", "type": "list" }),
            json!({}),
        );
        assert_eq!(top(&with_list), ["p1", "p2", "l1"]);
        // 排进列表里，成为它的第一个孩子
        let nested = insert_block(
            &fixture,
            &doc,
            json!({ "id": "i1", "type": "list_item", "content": "项" }),
            json!({ "parent": "l1" }),
        );
        assert_eq!(nested["document"]["children"][2]["children"][0]["id"], "i1");
        assert_ne!(nested["version"], with_list["version"], "每改一次版本都变");

        let doc_id = doc["document"]["id"].as_str().unwrap();
        assert_eq!(
            documents::get(
                &fixture.with_workspace(json!({ "doc_id": doc_id })),
                &fixture.knowledge
            )
            .unwrap(),
            nested,
            "再打开拿到的就是最后一次改动之后的树"
        );
    }

    #[tokio::test]
    async fn a_block_can_be_updated_moved_and_deleted() {
        let root = tempfile::tempdir().unwrap();
        let fixture = Fixture::new(root.path());
        let doc = new_document(&fixture, "笔记");
        let doc_id = doc["document"]["id"].as_str().unwrap();
        insert_block(
            &fixture,
            &doc,
            json!({ "id": "h1", "type": "heading", "content": "标题", "props": { "level": 2 } }),
            json!({}),
        );
        let with_p = insert_block(&fixture, &doc, paragraph("p1", "正文"), json!({}));

        // 改属性
        let level = update(
            &fixture.with_workspace(json!({
                "doc_id": doc_id,
                "block_id": "h1",
                "change": { "set_props": { "level": 3 } },
            })),
            &fixture.knowledge,
        )
        .unwrap();
        assert_eq!(level["document"]["children"][0]["props"]["level"], 3);
        // 给 null 是清掉正文
        let cleared = update(
            &fixture.with_workspace(json!({
                "doc_id": doc_id,
                "block_id": "p1",
                "change": { "content": null },
            })),
            &fixture.knowledge,
        )
        .unwrap();
        assert!(cleared["document"]["children"][1].get("content").is_none());
        // 挪到标题前面
        let moved = r#move(
            &fixture.with_workspace(json!({
                "doc_id": doc_id,
                "block_id": "p1",
                "to": { "before": "h1" },
            })),
            &fixture.knowledge,
        )
        .unwrap();
        assert_eq!(top(&moved), ["p1", "h1"]);
        // 删掉
        let deleted = delete(
            &fixture.with_workspace(json!({ "doc_id": doc_id, "block_id": "p1" })),
            &fixture.knowledge,
        )
        .unwrap();
        assert_eq!(top(&deleted), ["h1"]);
        assert_ne!(with_p["version"], deleted["version"]);
    }

    #[tokio::test]
    async fn search_returns_hits_with_their_text() {
        let root = tempfile::tempdir().unwrap();
        let fixture = Fixture::new(root.path());
        let one = new_document(&fixture, "甲");
        let two = new_document(&fixture, "乙");
        insert_block(&fixture, &one, paragraph("p1", "工具系统的笔记"), json!({}));
        insert_block(&fixture, &two, paragraph("p2", "别的内容"), json!({}));
        let one_id = one["document"]["id"].as_str().unwrap();

        let hits = search(
            &fixture.with_workspace(json!({ "query": "工具" })),
            &fixture.knowledge,
        )
        .unwrap();
        assert_eq!(
            hits["hits"],
            json!([{ "doc_id": one_id, "block_id": "p1", "body": "工具系统的笔记" }])
        );
        let none = search(
            &fixture.with_workspace(json!({
                "query": "工具",
                "doc_id": two["document"]["id"],
            })),
            &fixture.knowledge,
        )
        .unwrap();
        assert_eq!(none["hits"], json!([]), "可以只搜一篇");
    }

    #[tokio::test]
    async fn a_stale_version_is_refused_and_nothing_changes() {
        let root = tempfile::tempdir().unwrap();
        let fixture = Fixture::new(root.path());
        let doc = new_document(&fixture, "笔记");
        let doc_id = doc["document"]["id"].as_str().unwrap();
        let first = doc["version"].as_str().unwrap();

        let second = insert_block(&fixture, &doc, paragraph("p1", "一"), json!({}));
        // 还拿着第一版的版本号来改：拒绝
        let error = insert(
            &fixture.with_workspace(json!({
                "doc_id": doc_id,
                "version": first,
                "block": paragraph("p2", "二"),
            })),
            &fixture.knowledge,
        )
        .unwrap_err();
        assert!(matches!(error, AppError::VersionConflict(_)), "{error}");
        assert_eq!(
            documents::get(
                &fixture.with_workspace(json!({ "doc_id": doc_id })),
                &fixture.knowledge
            )
            .unwrap(),
            second,
            "被拒绝的改动没有落下"
        );
    }

    #[tokio::test]
    async fn backlinks_come_back_with_the_text_and_title_of_the_referrer() {
        let root = tempfile::tempdir().unwrap();
        let fixture = Fixture::new(root.path());
        let one = new_document(&fixture, "甲");
        let two = new_document(&fixture, "乙");
        let one_id = one["document"]["id"].as_str().unwrap();
        let two_id = two["document"]["id"].as_str().unwrap();
        insert_block(
            &fixture,
            &one,
            json!({ "id": "h1", "type": "heading", "content": "标题", "props": { "level": 1 } }),
            json!({}),
        );
        let own = format!("自己也提到 [这一段](wem://block/h1) 和 [本篇](wem://doc/{one_id})");
        insert_block(&fixture, &one, paragraph("p0", &own), json!({}));
        let seen = "见 [这一段](wem://block/h1)，还有 [外链](https://example.com)";
        insert_block(&fixture, &two, paragraph("p1", seen), json!({}));
        insert_block(
            &fixture,
            &two,
            json!({ "id": "e1", "type": "embed", "ref": "h1" }),
            json!({}),
        );
        insert_block(
            &fixture,
            &two,
            json!({ "id": "r1", "type": "document_ref", "ref": one_id }),
            json!({}),
        );

        // 按块查：文本块的正文跟着交回，embed 块没有正文
        let by_block = refs(
            &fixture.with_workspace(json!({ "block_id": "h1" })),
            &fixture.knowledge,
        )
        .unwrap();
        assert_eq!(
            by_block["refs"],
            json!([
                { "block_id": "p0", "doc_id": one_id, "doc_title": "甲", "body": own },
                { "block_id": "p1", "doc_id": two_id, "doc_title": "乙", "body": seen },
                { "block_id": "e1", "doc_id": two_id, "doc_title": "乙", "body": "" },
            ])
        );
        // 按文档查：指向文档本身的（r1、p0）和指向它的块的（p0、p1、e1），p0 只算一条
        let by_doc = refs(
            &fixture.with_workspace(json!({ "doc_id": one_id })),
            &fixture.knowledge,
        )
        .unwrap();
        let ids: Vec<&str> = by_doc["refs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["block_id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["p0", "p1", "e1", "r1"]);
        let none = refs(
            &fixture.with_workspace(json!({ "block_id": "nope" })),
            &fixture.knowledge,
        )
        .unwrap();
        assert_eq!(none["refs"], json!([]));

        for wrong in [json!({}), json!({ "block_id": "h1", "doc_id": one_id })] {
            let error = refs(&fixture.with_workspace(wrong), &fixture.knowledge).unwrap_err();
            assert!(matches!(error, AppError::BadRequest(_)), "{error}");
        }
    }

    #[tokio::test]
    async fn lookup_returns_whole_blocks_and_nulls_for_the_missing() {
        let root = tempfile::tempdir().unwrap();
        let fixture = Fixture::new(root.path());
        let one = new_document(&fixture, "甲");
        let two = new_document(&fixture, "乙");
        insert_block(
            &fixture,
            &one,
            json!({ "id": "l1", "type": "list", "children": [
                { "id": "i1", "type": "list_item", "content": "项" }
            ] }),
            json!({}),
        );
        insert_block(&fixture, &two, paragraph("p1", "正文"), json!({}));
        let one_id = one["document"]["id"].as_str().unwrap();
        let two_id = two["document"]["id"].as_str().unwrap();

        let looked = lookup(
            &fixture.with_workspace(json!({ "block_ids": ["l1", "p1", "nope"] })),
            &fixture.knowledge,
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
}
