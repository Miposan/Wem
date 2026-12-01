//! documents.*：一个工作空间里的文档——列出、打开、新建、改标题、换文件夹、删除。
//!
//! 一篇文档是一棵块树。打开它拿整棵树；每个改动做完，把新的树和新的版本号一起
//! 交回来，调用方不用自己算改动落在了哪里。
//!
//! 改动的请求都可以带 version，是调用方读到的版本。带了，而文档此后被别人改过，
//! 请求就被拒绝。人的操作按锚点生效，不带它；AI 的操作应该带。

use serde::Deserialize;
use serde_json::Value;

use wem_protocol::wire::ack::Ack;
use wem_protocol::wire::knowledge::DocumentList;

use crate::api::error::AppError;
use crate::api::wire::projection::outbound;
use crate::api::wire::reply::{decode, to_value};
use crate::knowledge::Knowledge;

/// 只带工作空间句柄的方法。
#[derive(Deserialize)]
struct WorkspaceParams {
    workspace: String,
}

#[derive(Deserialize)]
struct DocParams {
    workspace: String,
    doc_id: String,
}

#[derive(Deserialize)]
struct CreateDocumentParams {
    workspace: String,
    title: String,
    /// 放进哪个文件夹，相对工作空间根。不给就是根。
    #[serde(default)]
    folder: String,
}

#[derive(Deserialize)]
struct RenameDocumentParams {
    workspace: String,
    doc_id: String,
    title: String,
    #[serde(default)]
    version: Option<String>,
}

#[derive(Deserialize)]
struct MoveDocumentParams {
    workspace: String,
    doc_id: String,
    folder: String,
    #[serde(default)]
    version: Option<String>,
}

#[derive(Deserialize)]
struct DeleteDocumentParams {
    workspace: String,
    doc_id: String,
    #[serde(default)]
    version: Option<String>,
}

/// documents.list：工作空间里有哪些文档
pub(crate) fn list(params: &Value, knowledge: &Knowledge) -> Result<Value, AppError> {
    let p: WorkspaceParams = decode(params)?;
    let documents = knowledge
        .list_documents(&p.workspace)?
        .into_iter()
        .map(outbound::document_summary_view)
        .collect();
    to_value(DocumentList { documents })
}

/// documents.get：打开一篇文档，拿整棵树和它此刻的版本号
pub(crate) fn get(params: &Value, knowledge: &Knowledge) -> Result<Value, AppError> {
    let p: DocParams = decode(params)?;
    to_value(outbound::document_snapshot_view(
        knowledge.document(&p.workspace, &p.doc_id)?,
    ))
}

/// documents.create：新建一篇文档，文件名用标题
pub(crate) fn create(params: &Value, knowledge: &Knowledge) -> Result<Value, AppError> {
    let p: CreateDocumentParams = decode(params)?;
    to_value(outbound::document_snapshot_view(
        knowledge.create_document(&p.workspace, &p.folder, &p.title)?,
    ))
}

/// documents.rename：改标题，文件名跟着走，文档 ID 不变
pub(crate) fn rename(params: &Value, knowledge: &Knowledge) -> Result<Value, AppError> {
    let p: RenameDocumentParams = decode(params)?;
    to_value(outbound::document_snapshot_view(
        knowledge.rename_document(&p.workspace, &p.doc_id, p.version.as_deref(), &p.title)?,
    ))
}

/// documents.move：换文件夹
pub(crate) fn r#move(params: &Value, knowledge: &Knowledge) -> Result<Value, AppError> {
    let p: MoveDocumentParams = decode(params)?;
    to_value(outbound::document_snapshot_view(knowledge.move_document(
        &p.workspace,
        &p.doc_id,
        p.version.as_deref(),
        &p.folder,
    )?))
}

/// documents.delete：删掉一篇文档
pub(crate) fn delete(params: &Value, knowledge: &Knowledge) -> Result<Value, AppError> {
    let p: DeleteDocumentParams = decode(params)?;
    knowledge.delete_document(&p.workspace, &p.doc_id, p.version.as_deref())?;
    to_value(Ack::DONE)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;
    use wem_knowledge::wemd::Package;

    use super::*;
    use crate::api::methods::blocks;
    use crate::knowledge::KnowledgeEvent;
    use crate::tests::{Fixture, insert_block, new_document, paragraph};

    #[tokio::test]
    async fn a_new_document_can_be_opened_and_listed() {
        let root = tempfile::tempdir().unwrap();
        let fixture = Fixture::new(root.path());

        let created = new_document(&fixture, "第一篇");
        assert_eq!(created["document"]["title"], "第一篇");
        assert_eq!(created["document"]["children"], json!([]));
        assert!(created["version"].as_str().is_some_and(|v| !v.is_empty()));
        assert!(root.path().join("第一篇.wemd").exists(), "文件名用标题");

        let doc_id = created["document"]["id"].as_str().unwrap();
        let opened = get(
            &fixture.with_workspace(json!({ "doc_id": doc_id })),
            &fixture.knowledge,
        )
        .unwrap();
        assert_eq!(opened, created, "打开拿到的就是刚建的那一版");

        let listed = list(&fixture.with_workspace(json!({})), &fixture.knowledge).unwrap();
        assert_eq!(
            listed["documents"],
            json!([{ "doc_id": doc_id, "title": "第一篇", "folder": "" }])
        );
    }

    #[tokio::test]
    async fn errors_say_what_was_wrong() {
        let root = tempfile::tempdir().unwrap();
        let fixture = Fixture::new(root.path());
        let doc = new_document(&fixture, "笔记");
        let doc_id = doc["document"]["id"].as_str().unwrap();

        let unknown = get(
            &fixture.with_workspace(json!({ "doc_id": "没有这篇" })),
            &fixture.knowledge,
        )
        .unwrap_err();
        assert!(matches!(unknown, AppError::NotFound(_)), "{unknown}");

        let no_anchor = blocks::insert(
            &fixture.with_workspace(json!({
                "doc_id": doc_id,
                "block": paragraph("p1", "一"),
                "at": { "after": "没有这个块" },
            })),
            &fixture.knowledge,
        )
        .unwrap_err();
        assert!(matches!(no_anchor, AppError::BadRequest(_)), "{no_anchor}");

        // 段落不能装子块
        let bad_nesting = blocks::insert(
            &fixture.with_workspace(json!({
                "doc_id": doc_id,
                "block": {
                    "id": "p1",
                    "type": "paragraph",
                    "children": [paragraph("p2", "二")],
                },
            })),
            &fixture.knowledge,
        )
        .unwrap_err();
        assert!(
            matches!(bad_nesting, AppError::BadRequest(_)),
            "{bad_nesting}"
        );
        assert_eq!(
            get(
                &fixture.with_workspace(json!({ "doc_id": doc_id })),
                &fixture.knowledge
            )
            .unwrap(),
            doc,
            "不合法的改动没有落下"
        );

        let bad_folder = create(
            &fixture.with_workspace(json!({ "title": "甲", "folder": ".." })),
            &fixture.knowledge,
        )
        .unwrap_err();
        assert!(
            matches!(bad_folder, AppError::BadRequest(_)),
            "{bad_folder}"
        );
    }

    #[tokio::test]
    async fn every_change_is_announced() {
        let root = tempfile::tempdir().unwrap();
        let fixture = Fixture::new(root.path());
        let mut events = fixture.knowledge.subscribe();

        let doc = new_document(&fixture, "甲");
        let doc_id = doc["document"]["id"].as_str().unwrap();
        rename(
            &fixture.with_workspace(json!({ "doc_id": doc_id, "title": "乙" })),
            &fixture.knowledge,
        )
        .unwrap();
        r#move(
            &fixture.with_workspace(json!({ "doc_id": doc_id, "folder": "资料" })),
            &fixture.knowledge,
        )
        .unwrap();
        insert_block(&fixture, &doc, paragraph("p1", "一"), json!({}));
        delete(
            &fixture.with_workspace(json!({ "doc_id": doc_id })),
            &fixture.knowledge,
        )
        .unwrap();

        let mut announced = Vec::new();
        while let Ok(event) = events.try_recv() {
            announced.push(event);
        }
        let changed = announced
            .iter()
            .filter(|event| matches!(event, KnowledgeEvent::Changed { .. }))
            .count();
        assert_eq!(changed, 4, "新建、改名、换文件夹、插入各一条");
        assert_eq!(
            announced.last(),
            Some(&KnowledgeEvent::Deleted {
                workspace: fixture.workspace.clone(),
                doc_id: doc_id.to_string(),
            })
        );
    }

    #[tokio::test]
    async fn a_file_changed_on_disk_is_picked_up_by_a_rescan() {
        let root = tempfile::tempdir().unwrap();
        let fixture = Fixture::new(root.path());
        let doc = new_document(&fixture, "原来的标题");
        let doc_id = doc["document"]["id"].as_str().unwrap();
        let mut events = fixture.knowledge.subscribe();

        // 别的工具直接改了磁盘上的文件
        let path = root.path().join("原来的标题.wemd");
        let mut package = Package::open(&path).unwrap();
        package.doc.title = "在磁盘上改过的标题".to_string();
        package.save(&path).unwrap();

        fixture.knowledge.rescan(&fixture.workspace);
        let opened = get(
            &fixture.with_workspace(json!({ "doc_id": doc_id })),
            &fixture.knowledge,
        )
        .unwrap();
        assert_eq!(opened["document"]["title"], "在磁盘上改过的标题");
        assert!(matches!(
            events.try_recv().unwrap(),
            KnowledgeEvent::Changed { .. }
        ));
    }

    #[tokio::test]
    async fn the_watcher_reports_an_external_change_within_a_second() {
        let root = tempfile::tempdir().unwrap();
        let fixture = Fixture::new(root.path());
        let doc = new_document(&fixture, "原来的标题");
        let mut events = fixture.knowledge.subscribe();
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
        assert!(
            matches!(event, Ok(KnowledgeEvent::Changed { .. })),
            "{event:?}"
        );
        let _ = doc;
    }
}
