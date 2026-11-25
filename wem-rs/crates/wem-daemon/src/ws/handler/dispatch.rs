//! 方法总路由：method → 命名空间 → 各组的处理函数。

use wem_protocol::jsonrpc::{Request, Response};

use super::connection::{WsSink, WsState};
use super::respond::app_error_to_response;
use crate::error::AppError;
use crate::ws::{agent_rpc, audio_rpc, knowledge_rpc};

/// 方法名 → 命名空间（唯一的路由判据）。名字一律来自 wem_protocol::rpc::methods：
/// 客户端与 daemon 共用同一份常量，改名不会再各改一半（出过一次：客户端发
/// `session.create`、daemon 只认 `sessions.create`，建会话静默失败）
fn namespace_of(method: &str) -> Option<&'static str> {
    use wem_protocol::rpc::methods as m;
    if method.starts_with(m::SETTINGS_PREFIX) {
        Some("settings")
    } else if method.starts_with(m::AUDIO_PREFIX) {
        Some("audio")
    } else if method.starts_with(m::SESSIONS_PREFIX)
        || method.starts_with(m::SESSION_PREFIX)
        || method.starts_with(m::AGENT_PREFIX)
        || method == m::FOLDERS_LIST
        || method == m::SERVER_INFO
        || method == m::FOLDER_INFO
    {
        Some("agent")
    } else if method.starts_with(m::WORKSPACES_PREFIX) {
        Some("workspaces")
    } else if method.starts_with(m::DOCUMENTS_PREFIX) {
        Some("documents")
    } else if method.starts_with(m::ASSETS_PREFIX) {
        Some("assets")
    } else if method.starts_with(m::BLOCKS_PREFIX) {
        Some("blocks")
    } else {
        None
    }
}

/// method 总路由：按命名空间分派（判据见 namespace_of）
pub(super) async fn dispatch(req: &Request, state: &WsState, sink: &WsSink) -> Response {
    let id = req.id.clone();
    let result = match namespace_of(&req.method) {
        // 全组统一传**全名**：各组内的臂比的是全名常量，剥前缀再比会永远
        // 不命中（曾经这么错过一次，documents.* / blocks.* 全部报「未知 method」）
        Some("settings") => crate::settings::handle(&req.method, &req.params, &state.settings),
        Some("audio") => audio_rpc::handle(&req.method, &req.params, &state.daemon).await,
        Some("agent") => agent_rpc::handle(&req.method, &req.params, state, sink).await,
        // 这两组里面没有要等的事，是同步的
        Some("workspaces") => {
            knowledge_rpc::handle_workspace(&req.method, &req.params, &state.knowledge)
        }
        Some("documents") => {
            knowledge_rpc::handle_document(&req.method, &req.params, &state.knowledge)
        }
        // 资源进包要改文件，和改文档一样走工作空间的锁
        Some("assets") => knowledge_rpc::handle_asset(&req.method, &req.params, &state.knowledge),
        Some("blocks") => knowledge_rpc::handle_block(&req.method, &req.params, &state.knowledge),
        _ => Err(AppError::MethodNotFound(format!(
            "未知 method: {}",
            req.method
        ))),
    };

    match result {
        Ok(v) => Response::success(id, v),
        Err(e) => app_error_to_response(id, e),
    }
}

#[cfg(test)]
mod tests {
    use super::namespace_of;
    /// 协议表里的每个方法名都要能落到一个命名空间：方法名漂移吃过两次
    ///（客户端发 `session.create`／`sessions.search`，daemon 只认
    /// `sessions.create`／`session.search`），症状都是静默失败。名字现在两边
    /// 共用 wem_protocol::rpc::methods，这条测试盯「表里有名字、daemon 没路由」
    #[test]
    fn every_protocol_method_has_a_namespace() {
        for m in wem_protocol::rpc::methods::ALL {
            assert!(namespace_of(m).is_some(), "没有路由归属: {m}");
        }
        assert!(
            namespace_of("nonsense.method").is_none(),
            "无关方法不该被路由"
        );
    }
}
