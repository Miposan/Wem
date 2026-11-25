//! 订阅：session/agent 的订阅与取消，断线重连时的补发。
//!
//! 一条连接可以同时持有多条订阅，各有各的令牌；同一把键上新的替换旧的，取消按键找。

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use wem_agent::agent::SessionManager;
use wem_protocol::agent::event::AgentStreamEvent;
use wem_protocol::jsonrpc::{Request, Response};

use super::connection::{WsSink, WsState};
use super::forwarding::{SnapshotWatermark, forward_agent_events, forward_session_metadata};
use super::respond::{app_error_to_response, map_snapshot_error};

/// agent.subscribe 缺省返回的历史条数（客户端不传 limit 时）
const DEFAULT_HISTORY_LIMIT: u64 = 100;

pub(super) struct ConnectionSubscriptions {
    entries: Arc<Mutex<HashMap<String, CancellationToken>>>,
}

impl ConnectionSubscriptions {
    pub(super) fn new() -> Self {
        Self {
            entries: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub(super) async fn replace(&self, key: String, token: CancellationToken) {
        let mut entries = self.entries.lock().await;
        if let Some(old) = entries.insert(key, token) {
            old.cancel();
        }
    }

    pub(super) async fn cancel(&self, key: &str) -> bool {
        let token = self.entries.lock().await.remove(key);
        if let Some(token) = token {
            token.cancel();
            true
        } else {
            false
        }
    }
}

/// 订阅时带上了「我看到第 seq 条了」：从事件流里把之后的事件取出来，交给转发任务
/// 先补发。取不到就不补，水位回到快照的那一条，客户端按快照重建。
/// 交回的是水位、要补发的事件、以及有没有续传上（续传上了记的是从第几条之后）
async fn resume_or_snapshot(
    sessions: &Arc<SessionManager>,
    session_id: &str,
    agent_id: &str,
    since: Option<&Value>,
    snapshot_epoch: &str,
    snapshot_last_seq: u64,
) -> (SnapshotWatermark, Vec<AgentStreamEvent>, Option<u64>) {
    let fallback = || {
        (
            SnapshotWatermark::new(snapshot_epoch.to_string(), snapshot_last_seq),
            Vec::new(),
            None,
        )
    };
    // 位置认不出来就当没带：退回快照，不让一个坏参数把订阅挡住
    let Some(cursor) = since.and_then(|value| {
        serde_json::from_value::<wem_protocol::agent::snapshot::EventCursor>(value.clone()).ok()
    }) else {
        return fallback();
    };
    match sessions
        .replay_agent_events(session_id, agent_id, &cursor.epoch, cursor.seq)
        .await
    {
        // 水位记在补发的最后一条上：转发任务接着发实时事件时，这几条不会再发一遍
        Some(events) => {
            let last = events.last().map_or(cursor.seq, |event| event.seq);
            (
                SnapshotWatermark::new(cursor.epoch, last),
                events,
                Some(cursor.seq),
            )
        }
        None => fallback(),
    }
}

// ─── 订阅方法 ─────────────────────────────────────────────────────

/// session.subscribe：会话全景快照，加主 Agent 事件与会话元数据两条转发。
pub(super) async fn session_subscribe(
    req: Request,
    state: &WsState,
    sink: &WsSink,
    subscriptions: &ConnectionSubscriptions,
    closed: &CancellationToken,
) -> Response {
    let Some(session_id) = req
        .params
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    else {
        return Response::error(
            req.id,
            wem_protocol::jsonrpc::INVALID_PARAMS,
            "session.subscribe 需要 session_id".to_string(),
        );
    };
    // 先订阅、再取快照。反过来的话，两步之间产生的事件既不在快照里、
    // 也没人接住，永久丢失（界面停在半截消息）。订阅先到手后，快照之前
    // 的事件先堆在接收端，随后按快照水位去重。
    let Some(metadata) = state
        .daemon
        .session_manager
        .subscribe_session_metadata(session_id)
        .await
    else {
        return Response::error(
            req.id,
            wem_protocol::jsonrpc::NOT_FOUND,
            format!("session {session_id} 不存在"),
        );
    };
    let Some(events) = state
        .daemon
        .session_manager
        .subscribe_agent_events(session_id, wem_protocol::agent::config::MAIN_AGENT_ID)
        .await
    else {
        return Response::error(
            req.id,
            wem_protocol::jsonrpc::NOT_FOUND,
            format!("session {session_id} 的主 Agent 不存在"),
        );
    };
    let mut snapshot = match state
        .daemon
        .session_manager
        .session_snapshot(session_id)
        .await
    {
        Ok(snapshot) => snapshot,
        Err(e) => return app_error_to_response(req.id, map_snapshot_error(e)),
    };
    let (watermark, replay, resumed) = resume_or_snapshot(
        &state.daemon.session_manager,
        session_id,
        wem_protocol::agent::config::MAIN_AGENT_ID,
        req.params.get("since"),
        &snapshot.main_agent.stream_epoch,
        snapshot.main_agent.last_seq,
    )
    .await;
    snapshot.main_agent.resumed_from = resumed;
    // 两路订阅各持一个令牌：session.subscribe 同时开「元数据」与
    // 「主 Agent 事件」两条转发。若共用一个令牌，后续
    // agent.subscribe 替换 agent:<sid>:main 键时会 cancel 掉它，
    // 把元数据转发一并杀掉（协议允许一条连接同时持有多个订阅）
    let metadata_token = closed.child_token();
    let events_token = closed.child_token();
    subscriptions
        .replace(format!("session:{session_id}"), metadata_token.clone())
        .await;
    subscriptions
        .replace(
            format!(
                "agent:{session_id}:{}",
                wem_protocol::agent::config::MAIN_AGENT_ID
            ),
            events_token.clone(),
        )
        .await;
    tokio::spawn(forward_session_metadata(
        metadata,
        state.daemon.session_manager.clone(),
        session_id.to_string(),
        sink.clone(),
        metadata_token,
    ));
    tokio::spawn(forward_agent_events(
        events,
        watermark,
        replay,
        session_id.to_string(),
        wem_protocol::agent::config::MAIN_AGENT_ID.to_string(),
        sink.clone(),
        events_token,
    ));
    Response::success(
        req.id,
        serde_json::to_value(snapshot).unwrap_or(Value::Null),
    )
}

/// session.unsubscribe：停掉这个会话的两条转发。
pub(super) async fn session_unsubscribe(
    req: Request,
    subscriptions: &ConnectionSubscriptions,
) -> Response {
    let Some(session_id) = req
        .params
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    else {
        return Response::error(
            req.id,
            wem_protocol::jsonrpc::INVALID_PARAMS,
            "session.unsubscribe 需要 session_id".to_string(),
        );
    };
    let cancelled = subscriptions.cancel(&format!("session:{session_id}")).await;
    let agent_cancelled = subscriptions
        .cancel(&format!(
            "agent:{session_id}:{}",
            wem_protocol::agent::config::MAIN_AGENT_ID
        ))
        .await;
    Response::success(
        req.id,
        json!({ "ok": true, "cancelled": cancelled || agent_cancelled }),
    )
}

/// agent.subscribe：单个成员的事件流和它的快照。
pub(super) async fn agent_subscribe(
    req: Request,
    state: &WsState,
    sink: &WsSink,
    subscriptions: &ConnectionSubscriptions,
    closed: &CancellationToken,
) -> Response {
    let session_id = req
        .params
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty());
    let agent_id = req
        .params
        .get("agent_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty());
    let (Some(session_id), Some(agent_id)) = (session_id, agent_id) else {
        return Response::error(
            req.id,
            wem_protocol::jsonrpc::INVALID_PARAMS,
            "agent.subscribe 需要 session_id 和 agent_id".to_string(),
        );
    };
    // 先订阅、再取快照（同 session.subscribe：窗口内的事件不能丢）
    let Some(events) = state
        .daemon
        .session_manager
        .subscribe_agent_events(session_id, agent_id)
        .await
    else {
        return Response::error(
            req.id,
            wem_protocol::jsonrpc::NOT_FOUND,
            format!("agent {agent_id} 不存在"),
        );
    };
    let mut snapshot = match state
        .daemon
        .session_manager
        .agent_snapshot(
            session_id,
            agent_id,
            req.params.get("cursor").and_then(Value::as_str),
            req.params
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_HISTORY_LIMIT) as usize,
        )
        .await
    {
        Ok(snapshot) => snapshot,
        Err(e) => return app_error_to_response(req.id, map_snapshot_error(e)),
    };
    let (watermark, replay, resumed) = resume_or_snapshot(
        &state.daemon.session_manager,
        session_id,
        agent_id,
        req.params.get("since"),
        &snapshot.stream_epoch,
        snapshot.last_seq,
    )
    .await;
    snapshot.resumed_from = resumed;
    let token = closed.child_token();
    let key = format!("agent:{session_id}:{agent_id}");
    subscriptions.replace(key, token.clone()).await;
    tokio::spawn(forward_agent_events(
        events,
        watermark,
        replay,
        session_id.to_string(),
        agent_id.to_string(),
        sink.clone(),
        token,
    ));
    Response::success(
        req.id,
        serde_json::to_value(snapshot).unwrap_or(Value::Null),
    )
}

/// agent.unsubscribe：停掉单个成员的转发。
pub(super) async fn agent_unsubscribe(
    req: Request,
    subscriptions: &ConnectionSubscriptions,
) -> Response {
    let session_id = req
        .params
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty());
    let agent_id = req
        .params
        .get("agent_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty());
    let (Some(session_id), Some(agent_id)) = (session_id, agent_id) else {
        return Response::error(
            req.id,
            wem_protocol::jsonrpc::INVALID_PARAMS,
            "agent.unsubscribe 需要 session_id 和 agent_id".to_string(),
        );
    };
    let cancelled = subscriptions
        .cancel(&format!("agent:{session_id}:{agent_id}"))
        .await;
    Response::success(req.id, json!({ "ok": true, "cancelled": cancelled }))
}
