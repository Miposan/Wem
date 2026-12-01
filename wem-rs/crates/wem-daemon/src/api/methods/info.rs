//! folders.list / server.info / folder.info：服务与文件夹的只读信息。
//!
//! 这三个方法没有共同前缀，归一个文件是因为它们同一类东西：客户端展示用的只读查询，
//! 谁都不属于会话、知识库或配置。

use serde::Deserialize;
use serde_json::Value;

use wem_protocol::wire::folder_info::{FolderInfo, FolderList};
use wem_protocol::wire::server_info::ServerInfo;

use crate::api::error::AppError;
use crate::api::wire::connection::WsState;
use crate::api::wire::projection::outbound::folder_summary_view;
use crate::api::wire::reply::{decode, to_value};

/// folders.list：有会话活动的文件夹聚合（文件夹名、会话数、最近活跃）
pub(crate) fn folders_list(state: &WsState) -> Result<Value, AppError> {
    to_value(FolderList {
        folders: state
            .daemon
            .session_manager
            .list_folders()
            .iter()
            .map(folder_summary_view)
            .collect(),
    })
}

/// server.info：daemon 版本（git 短哈希 + dirty 标记）与协议版本。
/// 客户端连接时对比自己的，不一致说明 daemon 是没重启的旧版
pub(crate) fn server_info() -> Result<Value, AppError> {
    to_value(ServerInfo {
        version: wem_protocol::GIT_VERSION.to_string(),
        protocol_version: wem_protocol::wire::jsonrpc::PROTOCOL_VERSION,
    })
}

/// folder.info：文件夹名 + git 状态。采集只在内核做一份，客户端不再自己跑 git
pub(crate) async fn folder_info(params: &Value) -> Result<Value, AppError> {
    #[derive(Deserialize)]
    struct FolderParams {
        dir: String,
    }
    let p: FolderParams = decode(params)?;
    let path = std::path::PathBuf::from(&p.dir);
    // git 是子进程调用：挪到阻塞线程，不占 runtime
    let (name, (branch, dirty)) = tokio::task::spawn_blocking(move || {
        (
            wem_agent::folder::folder_name(&path),
            wem_agent::folder::git_status(&path),
        )
    })
    .await
    .map_err(|e| AppError::Internal(format!("文件夹信息采集失败: {e}")))?;
    // 用协议类型构造应答：字段名与客户端的接口形状由编译器对齐，不手拼 JSON
    to_value(FolderInfo {
        name,
        git_branch: branch,
        git_dirty: dirty,
    })
}
