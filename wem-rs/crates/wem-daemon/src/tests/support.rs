//! 知识库那几个命名空间的用例共用的家当：一个临时工作空间，和几个常用动作。

use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::api::methods::{blocks, documents};
use crate::knowledge::Knowledge;

/// 一个建在临时目录里的知识库，那个目录自己就是一个工作空间。
/// 用例里先建目录、后建它：后建的先放手，目录才删得掉。
pub(crate) struct Fixture {
    pub(crate) knowledge: Arc<Knowledge>,
    pub(crate) workspace: String,
}

impl Fixture {
    pub(crate) fn new(root: &Path) -> Self {
        let knowledge = Knowledge::load(&root.join("workspaces.json"));
        let workspace = knowledge.init(root).unwrap();
        Self {
            knowledge,
            workspace: workspace.id,
        }
    }

    /// 用例只写和这一步有关的参数：工作空间的句柄自动带上
    pub(crate) fn with_workspace(&self, mut params: Value) -> Value {
        params["workspace"] = json!(self.workspace);
        params
    }
}

/// 建一篇文档，交回新文档的那一版
pub(crate) fn new_document(fixture: &Fixture, title: &str) -> Value {
    documents::create(
        &fixture.with_workspace(json!({ "title": title })),
        &fixture.knowledge,
    )
    .unwrap()
}

/// 插一个块，交回改完的树
pub(crate) fn insert_block(fixture: &Fixture, doc: &Value, block: Value, at: Value) -> Value {
    blocks::insert(
        &fixture.with_workspace(json!({
            "doc_id": doc["document"]["id"],
            "block": block,
            "at": at,
        })),
        &fixture.knowledge,
    )
    .unwrap()
}

pub(crate) fn paragraph(id: &str, content: &str) -> Value {
    json!({ "id": id, "type": "paragraph", "content": content })
}

/// 顶层块的 ID，按顺序
pub(crate) fn top(doc: &Value) -> Vec<String> {
    doc["document"]["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|block| block["id"].as_str().unwrap().to_string())
        .collect()
}
