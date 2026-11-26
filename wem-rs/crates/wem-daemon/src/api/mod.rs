//! 接入层：解参数、调应用层、把结果和错误翻成线上的形状。业务判断不在这里。
//!
//! - wire — 线上那半边：握手与鉴权、回包形状、发送队列、订阅与事件转发
//! - methods — 一个协议命名空间一个文件（文件名就是命名空间前缀），一个方法一个函数
//! - error — 领域错误 ↔ JSON-RPC 错误码，全 crate 唯一的翻译处
//!
//! 唯一的 method → 处理函数的路由表是本文件的 dispatch：wem_protocol::rpc::methods 的方法名
//! 常量是唯一来源，每个方法名一条臂。没有按前缀猜归属的第二张表——名字漂移吃过两次
//! （客户端发 session.create、daemon 只认 sessions.create，两边都静默失败）。
//!
//! 四个订阅方法在这张表里也各有一条臂：它们要动这条连接自己的转发任务，所以
//! 回包由 stream 直接拼（错误码仍走 api::error）。

mod error;
pub(crate) mod methods;
mod wire;

pub(crate) use error::AppError;
pub(crate) use wire::connection::{WsState, ws_handler};
pub(crate) use wire::stream::{WsSink, spawn_knowledge_broadcaster};

use wem_protocol::jsonrpc::{Request, Response};
use wem_protocol::rpc::methods as m;

use methods::{
    agent, assets, audio, blocks, documents, info, session, sessions, settings, workspaces,
};
use wire::connection::Connection;
use wire::{reply, stream};

/// 一条请求的出路：按方法名找处理函数，应答按请求 id 编号。
pub(crate) async fn dispatch(req: Request, state: &WsState, conn: &Connection) -> Response {
    let Request {
        id, method, params, ..
    } = req;
    match method.as_str() {
        // ─── 会话生命周期（sessions.*）────────────────────────────
        m::SESSIONS_CREATE => reply::answer(id, sessions::create(&params, state)),
        m::SESSIONS_LIST => reply::answer(id, sessions::list(&params, state)),
        m::SESSIONS_UNLOAD => reply::answer(id, sessions::unload(&params, state).await),
        m::SESSIONS_DESTROY => reply::answer(id, sessions::destroy(&params, state).await),
        m::SESSIONS_SET_MODEL => reply::answer(id, sessions::set_model(&params, state).await),
        // ─── 会话内操作（session.*）──────────────────────────────
        m::SESSION_SEND => reply::answer(id, session::send(&params, state, &conn.sink)),
        m::SESSION_SEND_TO_SUB_AGENT => {
            reply::answer(id, session::send_to_sub_agent(&params, state).await)
        }
        m::SESSION_ABORT => reply::answer(id, session::abort(&params, state).await),
        m::SESSION_CLEAR => reply::answer(id, session::clear(&params, state).await),
        m::SESSION_COMMANDS => reply::answer(id, session::commands()),
        m::SESSION_COMPACT => reply::answer(id, session::compact(&params, state).await),
        m::SESSION_DEQUEUE => reply::answer(id, session::dequeue(&params, state).await),
        m::SESSION_LIST_FILES => reply::answer(id, session::list_files(&params, state).await),
        m::SESSION_PERMISSIONS => reply::answer(id, session::permissions(&params, state).await),
        m::SESSION_RESOLVE_PERMISSION => {
            reply::answer(id, session::resolve_permission(&params, state).await)
        }
        m::SESSION_RESOLVE_QUESTION => {
            reply::answer(id, session::resolve_question(&params, state).await)
        }
        m::SESSION_REWIND => reply::answer(id, session::rewind(&params, state).await),
        m::SESSION_REWIND_POINTS => reply::answer(id, session::rewind_points(&params, state).await),
        m::SESSION_REWIND_CONVERSATION => {
            reply::answer(id, session::rewind_conversation(&params, state).await)
        }
        m::SESSION_SEARCH => reply::answer(id, session::search(&params, state).await),
        m::SESSION_SNAPSHOTS => reply::answer(id, session::snapshots(&params, state).await),
        m::SESSION_TASK_OUTPUT => reply::answer(id, session::task_output(&params, state).await),
        m::SESSION_TASK_TERMINATE => {
            reply::answer(id, session::task_terminate(&params, state).await)
        }
        m::SESSION_UPDATE_CONTEXT => {
            reply::answer(id, session::update_context(&params, state).await)
        }
        // ─── 订阅：这条连接自己的转发任务 ─────────────────────────
        m::SESSION_SUBSCRIBE => stream::session_subscribe(id, &params, state, conn).await,
        m::SESSION_UNSUBSCRIBE => stream::session_unsubscribe(id, &params, conn).await,
        m::AGENT_SUBSCRIBE => stream::agent_subscribe(id, &params, state, conn).await,
        m::AGENT_UNSUBSCRIBE => stream::agent_unsubscribe(id, &params, conn).await,
        // ─── agent 级（agent.*）──────────────────────────────────
        m::AGENT_CANCEL => reply::answer(id, agent::cancel(&params, state).await),
        m::AGENT_CONTEXT => reply::answer(id, agent::context(&params, state).await),
        m::AGENT_HISTORY => reply::answer(id, agent::history(&params, state).await),
        m::AGENT_MODEL_LIST => reply::answer(id, agent::model_list(state)),
        m::AGENT_STATS => reply::answer(id, agent::stats(state)),
        m::AGENT_CONFIG_READ => reply::answer(id, agent::config_read()),
        m::AGENT_CONFIG_WRITE => reply::answer(id, agent::config_write(&params, state).await),
        m::AGENT_PROVIDER_MODELS => reply::answer(id, agent::provider_models(&params).await),
        m::AGENT_MCP_STATUS => reply::answer(id, agent::mcp_status(state)),
        // ─── 知识库（workspaces.* / documents.* / blocks.* / assets.*）──
        m::WORKSPACES_OPEN => reply::answer(id, workspaces::open(&params, &state.knowledge)),
        m::WORKSPACES_INIT => reply::answer(id, workspaces::init(&params, &state.knowledge)),
        m::WORKSPACES_LIST => reply::answer(id, workspaces::list(&state.knowledge)),
        m::WORKSPACES_CLOSE => reply::answer(id, workspaces::close(&params, &state.knowledge)),
        m::DOCUMENTS_LIST => reply::answer(id, documents::list(&params, &state.knowledge)),
        m::DOCUMENTS_GET => reply::answer(id, documents::get(&params, &state.knowledge)),
        m::DOCUMENTS_CREATE => reply::answer(id, documents::create(&params, &state.knowledge)),
        m::DOCUMENTS_RENAME => reply::answer(id, documents::rename(&params, &state.knowledge)),
        m::DOCUMENTS_MOVE => reply::answer(id, documents::r#move(&params, &state.knowledge)),
        m::DOCUMENTS_DELETE => reply::answer(id, documents::delete(&params, &state.knowledge)),
        m::BLOCKS_INSERT => reply::answer(id, blocks::insert(&params, &state.knowledge)),
        m::BLOCKS_UPDATE => reply::answer(id, blocks::update(&params, &state.knowledge)),
        m::BLOCKS_MOVE => reply::answer(id, blocks::r#move(&params, &state.knowledge)),
        m::BLOCKS_DELETE => reply::answer(id, blocks::delete(&params, &state.knowledge)),
        m::BLOCKS_SEARCH => reply::answer(id, blocks::search(&params, &state.knowledge)),
        m::BLOCKS_REFS => reply::answer(id, blocks::refs(&params, &state.knowledge)),
        m::BLOCKS_LOOKUP => reply::answer(id, blocks::lookup(&params, &state.knowledge)),
        m::ASSETS_PUT => reply::answer(id, assets::put(&params, &state.knowledge)),
        // ─── 设置与语音（settings.* / audio.*）───────────────────
        m::SETTINGS_GET => reply::answer(id, settings::get(&state.settings)),
        m::SETTINGS_SET => reply::answer(id, settings::set(&params, &state.settings)),
        m::AUDIO_STATUS => reply::answer(id, audio::status(&state.daemon)),
        m::AUDIO_TRANSCRIBE => reply::answer(id, audio::transcribe(&params, &state.daemon).await),
        m::AUDIO_CONFIG_READ => reply::answer(id, audio::config_read()),
        m::AUDIO_CONFIG_WRITE => {
            reply::answer(id, audio::config_write(&params, &state.daemon).await)
        }
        // ─── 其它（服务与文件夹信息）─────────────────────────────
        m::FOLDERS_LIST => reply::answer(id, info::folders_list(state)),
        m::SERVER_INFO => reply::answer(id, info::server_info()),
        m::FOLDER_INFO => reply::answer(id, info::folder_info(&params).await),
        _ => error::to_response(
            id,
            AppError::MethodNotFound(format!("未知 method: {method}")),
        ),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, RwLock};

    use dashmap::DashMap;
    use serde_json::json;
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    use wem_agent::agent::SessionManager;
    use wem_agent::agent::tools::{McpManager, ToolRegistry};
    use wem_protocol::agent::audio::AudioConfig;
    use wem_protocol::jsonrpc::{Id, METHOD_NOT_FOUND, Request};

    use super::*;
    use crate::knowledge::Knowledge;
    use crate::settings::SettingsState;
    use crate::state::AgentDefaults;
    use wire::stream::ConnectionSubscriptions;

    /// 空内核 + 空知识库 + 临时数据目录：只为把路由跑通，用例不看处理结果
    fn ws_state(home: &std::path::Path) -> WsState {
        WsState {
            daemon: Arc::new(crate::DaemonState {
                session_manager: Arc::new(SessionManager::new()),
                mcp_align: crate::mcp_align::McpAligner::spawn(
                    Arc::new(McpManager::new()),
                    Arc::new(ToolRegistry::new()),
                ),
                audio: Arc::new(RwLock::new(AudioConfig::default())),
                agent_defaults: Arc::new(RwLock::new(AgentDefaults::default())),
            }),
            knowledge: Knowledge::load(&home.join("workspaces.json")),
            connections: Arc::new(DashMap::new()),
            next_conn_id: Arc::new(AtomicUsize::new(0)),
            settings: SettingsState {
                data_dir: home.to_path_buf(),
            },
        }
    }

    /// 一条没有 socket、也没有订阅的连接：写端交回时它的接收端要活到用例结束，
    /// 否则推送会看到「连接已断」
    fn connection() -> (Connection, mpsc::Receiver<axum::extract::ws::Message>) {
        let (sink, outbox) = mpsc::channel(8);
        (
            Connection {
                sink,
                subscriptions: ConnectionSubscriptions::new(),
                closed: CancellationToken::new(),
            },
            outbox,
        )
    }

    /// 协议表里的每个方法名都要路由到处理函数。路由表按字符串 match，编译器看不见
    /// 少了一条臂，漏掉的方法客户端只收到「未知 method」，没有任何编译期信号——
    /// 名字漂移已经静默失败过两次（见 wem_protocol::rpc 的文件头），这条盯
    /// 「表里有名字、daemon 没路由」。
    /// 参数一律给空对象：每个方法都会走到解参数那一步，交出什么错误都行，
    /// 只有「未知 method」是不允许的。
    #[tokio::test]
    async fn every_protocol_method_reaches_a_handler() {
        let home = tempfile::tempdir().unwrap();
        let state = ws_state(home.path());
        let (conn, _outbox) = connection();

        for method in wem_protocol::rpc::methods::ALL {
            let response =
                dispatch(Request::new(Id::Num(1), method, json!({})), &state, &conn).await;
            assert_ne!(
                response.error.map(|error| error.code),
                Some(METHOD_NOT_FOUND),
                "{method} 没有路由归属"
            );
        }

        let unknown = dispatch(
            Request::new(Id::Num(2), "nonsense.method", json!({})),
            &state,
            &conn,
        )
        .await;
        assert_eq!(
            unknown.error.map(|error| error.code),
            Some(METHOD_NOT_FOUND),
            "协议表里没有的方法要明确报出来，不是静默成功"
        );
    }
}
