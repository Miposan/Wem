//! 知识库那几个命名空间的用例共用的家当：一个临时工作空间，和几个常用动作。

use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};

use wem_agent::agent::SessionRegistry;
use wem_agent::agent::hook::HookEngine;
use wem_agent::agent::tools::ToolRegistry;

use crate::api::methods::{blocks, documents};
use crate::knowledge::Knowledge;

/// 本进程的 WEM_DATA_ROOT 与家目录（USERPROFILE / HOME）指到同一个独占临时目录：
/// 用例不再读写真实的开发数据根（exe 往上找 .git 得到的那份 .wem_develop），也不在
/// 真实家目录里建 ~/.wem。家目录必须一起搬：WEM_DATA_ROOT 管不到它，全局助手的
/// 工作区（~/.wem/workspace）与全局权限配置直接读家目录。
///
/// 触碰数据根之前必须调用：环境变量是进程级的，晚一步就已经读进去了。目录
/// 不删——静态量在进程退出时不跑析构，能覆盖整个测试进程生命周期的只有不删；
/// 名字带前缀，跑完留在系统临时目录里的垃圾一眼认得出。
pub(crate) fn init_test_data_root() {
    static DATA_ROOT: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    DATA_ROOT.get_or_init(|| {
        let dir = tempfile::Builder::new()
            .prefix("wem-test-")
            .tempdir()
            .expect("系统临时目录不可用，测试无法隔离数据根");
        // SAFETY: 只在第一次进入时写一次，此后不再修改；进程内并发读安全
        unsafe {
            std::env::set_var("WEM_DATA_ROOT", dir.path());
            // ~ 只认这两个变量（Windows 优先 USERPROFILE），家目录跟着搬
            std::env::set_var("USERPROFILE", dir.path());
            std::env::set_var("HOME", dir.path());
        }
        dir
    });
}

/// 一个带库的会话表：卸载之后要能从库重建，才谈得上订阅跨卸载
pub(crate) fn hub_with_db() -> Arc<SessionRegistry> {
    Arc::new(SessionRegistry::with_db(
        wem_agent::repo::init_memory_db(),
        Default::default(),
        wem_agent_core::model::ModelRegistry::empty(),
        ToolRegistry::new(),
        HookEngine::new(Vec::new()),
    ))
}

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
