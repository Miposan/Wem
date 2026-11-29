//! workspaces.*：打开着的工作空间——打开、初始化、列出、关闭。
//!
//! 工作空间是一个文件夹加它的 .wem。先打开一个文件夹成为工作空间，拿到它的句柄，
//! documents.* / blocks.* / assets.* 都带着这个句柄。

use std::path::Path;

use serde_json::Value;

use wem_protocol::wire::ack::Ack;
use wem_protocol::wire::knowledge::{
    WorkspacesCloseParams, WorkspacesListResult, WorkspacesOpenParams, WorkspacesOpenResult,
};

use crate::api::error::AppError;
use crate::api::wire::reply::{decode, to_value};
use crate::knowledge::Knowledge;

/// workspaces.open：把一个文件夹打开成工作空间。它还不是工作空间时拒绝，
/// 客户端凭这个错误码提示「在这里初始化」
pub(crate) fn open(params: &Value, knowledge: &Knowledge) -> Result<Value, AppError> {
    let p: WorkspacesOpenParams = decode(params)?;
    let workspace = knowledge.open(Path::new(&p.path))?;
    to_value(WorkspacesOpenResult { workspace })
}

/// workspaces.init：在一个文件夹里初始化工作空间，然后打开它。已经初始化过就直接打开
pub(crate) fn init(params: &Value, knowledge: &Knowledge) -> Result<Value, AppError> {
    let p: WorkspacesOpenParams = decode(params)?;
    let workspace = knowledge.init(Path::new(&p.path))?;
    to_value(WorkspacesOpenResult { workspace })
}

/// workspaces.list：打开着的工作空间，按文件夹路径排
pub(crate) fn list(knowledge: &Knowledge) -> Result<Value, AppError> {
    to_value(WorkspacesListResult {
        workspaces: knowledge.list(),
    })
}

/// workspaces.close：不再打开一个工作空间，文件夹一个字节不动
pub(crate) fn close(params: &Value, knowledge: &Knowledge) -> Result<Value, AppError> {
    let p: WorkspacesCloseParams = decode(params)?;
    if !knowledge.close(&p.workspace) {
        return Err(AppError::NotFound(format!(
            "没有打开句柄是 {} 的工作空间",
            p.workspace
        )));
    }
    to_value(Ack::DONE)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::documents;
    use super::*;

    /// 在指定的工作空间里建一篇文档。测多个工作空间时用，平时用 crate::tests::new_document
    fn create_in(knowledge: &Knowledge, workspace: &str, title: &str) -> Value {
        documents::create(
            &json!({ "workspace": workspace, "title": title }),
            knowledge,
        )
        .unwrap()
    }

    #[tokio::test]
    async fn initializing_a_folder_makes_it_a_workspace_and_workspaces_keep_to_themselves() {
        let home = tempfile::tempdir().unwrap();
        let first = home.path().join("甲");
        let second = home.path().join("乙");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let knowledge = Knowledge::load(&home.path().join("workspaces.json"));
        assert!(knowledge.list().is_empty(), "还没打开任何工作空间");

        // 还没初始化：打开它会被拒，界面凭这个错误码提示「在这里初始化」
        assert!(matches!(
            open(&json!({ "path": first }), &knowledge),
            Err(AppError::NotInitialized(_))
        ));
        assert!(!first.join(".wem").exists(), "打开不写任何东西");

        // 初始化一个文件夹：里面多出 .wem 和索引，交回一个句柄
        let opened = init(&json!({ "path": first }), &knowledge).unwrap();
        let first_id = opened["workspace"]["id"].as_str().unwrap().to_string();
        assert_eq!(opened["workspace"]["name"], "甲");
        assert!(first.join(".wem").join("index.sqlite").is_file());
        assert_eq!(
            std::fs::read_to_string(first.join(".wem").join(".gitignore")).unwrap(),
            "*\n",
            "自带一条星号的忽略规则"
        );
        // 同一个文件夹再打开，还是原来的句柄
        let again = open(&json!({ "path": first }), &knowledge).unwrap();
        assert_eq!(again["workspace"]["id"], opened["workspace"]["id"]);

        let other = init(&json!({ "path": second }), &knowledge).unwrap();
        let second_id = other["workspace"]["id"].as_str().unwrap().to_string();
        assert_ne!(second_id, first_id, "两个工作空间两个句柄");
        let listed = list(&knowledge).unwrap();
        let roots: Vec<&str> = listed["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .map(|workspace| workspace["root"].as_str().unwrap())
            .collect();
        assert_eq!(roots.len(), 2);
        let mut sorted = roots.clone();
        sorted.sort_unstable();
        assert_eq!(roots, sorted, "按路径排");
        assert!(
            roots.iter().any(|root| root.ends_with("甲"))
                && roots.iter().any(|root| root.ends_with("乙")),
            "两个工作空间都在: {roots:?}"
        );

        // 各有各的文档：拿乙的句柄去开甲的文档，找不到
        let mine = create_in(&knowledge, &first_id, "甲的笔记");
        create_in(&knowledge, &second_id, "乙的笔记");
        let count = |workspace: &str| {
            documents::list(&json!({ "workspace": workspace }), &knowledge).unwrap()["documents"]
                .as_array()
                .unwrap()
                .len()
        };
        assert_eq!(count(&first_id), 1);
        assert_eq!(count(&second_id), 1);
        let wrong_workspace = documents::get(
            &json!({ "workspace": second_id, "doc_id": mine["document"]["id"] }),
            &knowledge,
        )
        .unwrap_err();
        assert!(
            matches!(wrong_workspace, AppError::NotFound(_)),
            "{wrong_workspace}"
        );

        // 句柄不对：工作空间没有打开，或者已经被关掉
        let unknown = documents::list(&json!({ "workspace": "s99" }), &knowledge).unwrap_err();
        assert!(matches!(unknown, AppError::NotFound(_)), "{unknown}");

        // 关掉一个：列表里没了，文件夹一点不动
        assert_eq!(
            close(&json!({ "workspace": first_id }), &knowledge).unwrap(),
            json!({ "ok": true })
        );
        assert_eq!(knowledge.list().len(), 1);
        assert!(first.join(".wem").is_dir(), "关掉工作空间不动文件夹");
        assert!(
            matches!(
                close(&json!({ "workspace": first_id }), &knowledge),
                Err(AppError::NotFound(_))
            ),
            "关过的再关，找不到"
        );

        // 不存在的地方、不是一个文件夹的地方，都打不开
        for path in [
            home.path().join("没有这个"),
            home.path().join("workspaces.json"),
        ] {
            let error = open(&json!({ "path": path }), &knowledge).unwrap_err();
            assert!(matches!(error, AppError::BadRequest(_)), "{error}");
        }
    }
}
