//! sessions.* / session.* / agent.* / folders.* RPC handler —— 会话 / 聊天 / 权限 / 模型 / 统计 / 文件夹聚合
//!
//! 按方法族分成三份：sessions 是会话生命周期，session 是会话内操作，
//! agent_level 是 agent 级信息与模型配置。参数 struct 和处理函数同文件，
//! 改协议时不用跨文件跳。

use serde::Deserialize;
use serde_json::Value;

use crate::error::AppError;
use crate::ws::{WsSink, WsState};

mod agent_level;
mod session;
mod sessions;

use agent_level::handle_agent;
use session::handle_session;
use sessions::handle_sessions;

/// 只带会话 id 的方法。
#[derive(Deserialize)]
pub(super) struct SessionIdParams {
    pub(super) session_id: String,
}

/// method 总入口（dispatch 传全名，臂直接比 wem_protocol::rpc::methods 常量）。
pub(super) async fn handle(
    method: &str,
    params: &Value,
    state: &WsState,
    sink: &WsSink,
) -> Result<Value, AppError> {
    if method.starts_with(wem_protocol::rpc::methods::SESSIONS_PREFIX) {
        return handle_sessions(method, params, state).await;
    }
    if method.starts_with(wem_protocol::rpc::methods::SESSION_PREFIX) {
        return handle_session(method, params, state, sink).await;
    }
    handle_agent(method, params, state).await
}
