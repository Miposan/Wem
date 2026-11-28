//! 连接上的流：发送队列、订阅、事件转发、epoch+seq 续传、变更广播。
//!
//! 每条连接只有一个发送队列（有界 mpsc）和一个独占 socket 的 writer 任务；订阅
//! 建立后的转发任务都只往这个队列投递。队列满时等待而不是丢帧：实时流不可回放，
//! 丢一条客户端状态就永久残缺（流式文本截断、工具卡停在半截）而它无从察觉。
//! 唯一允许丢的地方是落后时能显式让客户端重新同步的两条路（agent 事件落后 →
//! agent.error；会话元数据落后 → 重推全量）。

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket};
use dashmap::DashMap;
use futures::sink::SinkExt;
use futures::stream::SplitSink;
use serde_json::{Value, json};
use tokio::sync::{Mutex, broadcast, mpsc};
use tokio_util::sync::CancellationToken;

use wem_agent::agent::SessionRegistry;
use wem_protocol::wire::ack::UnsubscribeAck;
use wem_protocol::wire::agent::event::AgentStreamEvent;
use wem_protocol::wire::agent::session::AgentErrorNotification;
use wem_protocol::wire::jsonrpc::{Id, Response};
use wem_protocol::wire::knowledge::DocumentChangeNotification;
use wem_protocol::wire::rpc::notifications;

use super::connection::{Connection, WsState};
use super::reply;
use crate::api::DEFAULT_HISTORY_LIMIT;
use crate::api::error::{map_snapshot_error, to_response};
use crate::knowledge::{Knowledge, KnowledgeEvent};

/// 每条连接的发送队列深度
const CONNECTION_OUTBOX: usize = 256;

/// 一条连接的发送端：所有推送方只持有它
pub(crate) type WsSink = mpsc::Sender<Message>;

// ─── 发送队列 ───────────────────────────────────────────────────

/// 开出发送队列，并起一个独占 socket 写半边的 writer 任务。
/// 写端全关或写失败 → 任务结束 → 取消关闭令牌（转发任务与读循环随之收场）。
pub(crate) fn start_writer(
    mut socket: SplitSink<WebSocket, Message>,
    closed: CancellationToken,
) -> WsSink {
    let (sink, mut outbox) = mpsc::channel(CONNECTION_OUTBOX);
    tokio::spawn(async move {
        while let Some(message) = outbox.recv().await {
            if socket.send(message).await.is_err() {
                break;
            }
        }
        closed.cancel();
    });
    sink
}

/// 一次推送的结果：送达 / 连接已断（终止转发任务）
enum SendOutcome {
    Sent,
    Closed,
}

/// 推一条通知。一次序列化：参数直接内联进通知（先 to_value 建 Value 树、再
/// to_string 遍历它，是每条通知每连接两遍分配）
async fn notify<T: serde::Serialize>(sink: &WsSink, method: &str, params: &T) -> SendOutcome {
    let text = serde_json::to_string(&wem_protocol::wire::jsonrpc::NotificationRef::new(
        method, params,
    ))
    .unwrap_or_default();
    // 队列满时等待而不是丢帧：压力留给本连接自己的转发任务，广播随即落到
    // RecvError::Lagged——那条路径已带显式的「重取状态」通知
    match sink.send(Message::Text(text.into())).await {
        Ok(()) => SendOutcome::Sent,
        // 写端关闭 = 连接没了：转发任务可以退出
        Err(_) => SendOutcome::Closed,
    }
}

// ─── 订阅 ───────────────────────────────────────────────────────

/// 一条连接持有的订阅：键 → 终止令牌。一条连接可以同时持有多条订阅，
/// 同一把键上新的替换旧的，取消按键找。
pub(crate) struct ConnectionSubscriptions {
    entries: Arc<Mutex<HashMap<String, CancellationToken>>>,
}

impl ConnectionSubscriptions {
    pub(crate) fn new() -> Self {
        Self {
            entries: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    async fn replace(&self, key: String, token: CancellationToken) {
        let mut entries = self.entries.lock().await;
        if let Some(old) = entries.insert(key, token) {
            old.cancel();
        }
    }

    async fn cancel(&self, key: &str) -> bool {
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
    sessions: &Arc<SessionRegistry>,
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
        serde_json::from_value::<wem_protocol::wire::agent::snapshot::EventCursor>(value.clone())
            .ok()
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
pub(crate) async fn session_subscribe(
    id: Id,
    params: &Value,
    state: &WsState,
    conn: &Connection,
) -> Response {
    let Some(session_id) = params
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    else {
        return Response::error(
            id,
            wem_protocol::wire::jsonrpc::INVALID_PARAMS,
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
            id,
            wem_protocol::wire::jsonrpc::NOT_FOUND,
            format!("session {session_id} 不存在"),
        );
    };
    let Some(events) = state
        .daemon
        .session_manager
        .subscribe_agent_events(session_id, wem_protocol::wire::agent::kind::MAIN_AGENT_ID)
        .await
    else {
        return Response::error(
            id,
            wem_protocol::wire::jsonrpc::NOT_FOUND,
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
        Err(e) => return to_response(id, map_snapshot_error(e)),
    };
    let (watermark, replay, resumed) = resume_or_snapshot(
        &state.daemon.session_manager,
        session_id,
        wem_protocol::wire::agent::kind::MAIN_AGENT_ID,
        params.get("since"),
        &snapshot.main_agent.stream_epoch,
        snapshot.main_agent.last_seq,
    )
    .await;
    snapshot.main_agent.resumed_from = resumed;
    // 两路订阅各持一个令牌：session.subscribe 同时开「元数据」与
    // 「主 Agent 事件」两条转发。若共用一个令牌，后续
    // agent.subscribe 替换 agent:<sid>:main 键时会 cancel 掉它，
    // 把元数据转发一并杀掉（协议允许一条连接同时持有多个订阅）
    let metadata_token = conn.closed.child_token();
    let events_token = conn.closed.child_token();
    conn.subscriptions
        .replace(format!("session:{session_id}"), metadata_token.clone())
        .await;
    conn.subscriptions
        .replace(
            format!(
                "agent:{session_id}:{}",
                wem_protocol::wire::agent::kind::MAIN_AGENT_ID
            ),
            events_token.clone(),
        )
        .await;
    tokio::spawn(forward_session_metadata(
        metadata,
        state.daemon.session_manager.clone(),
        session_id.to_string(),
        conn.sink.clone(),
        metadata_token,
    ));
    tokio::spawn(forward_agent_events(
        events,
        watermark,
        replay,
        session_id.to_string(),
        wem_protocol::wire::agent::kind::MAIN_AGENT_ID.to_string(),
        conn.sink.clone(),
        events_token,
    ));
    reply::success(id, snapshot)
}

/// session.unsubscribe：停掉这个会话的两条转发。
pub(crate) async fn session_unsubscribe(id: Id, params: &Value, conn: &Connection) -> Response {
    let Some(session_id) = params
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    else {
        return Response::error(
            id,
            wem_protocol::wire::jsonrpc::INVALID_PARAMS,
            "session.unsubscribe 需要 session_id".to_string(),
        );
    };
    let cancelled = conn
        .subscriptions
        .cancel(&format!("session:{session_id}"))
        .await;
    let agent_cancelled = conn
        .subscriptions
        .cancel(&format!(
            "agent:{session_id}:{}",
            wem_protocol::wire::agent::kind::MAIN_AGENT_ID
        ))
        .await;
    reply::success(
        id,
        UnsubscribeAck {
            ok: true,
            cancelled: cancelled || agent_cancelled,
        },
    )
}

/// agent.subscribe：单个成员的事件流和它的快照。
pub(crate) async fn agent_subscribe(
    id: Id,
    params: &Value,
    state: &WsState,
    conn: &Connection,
) -> Response {
    let session_id = params
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty());
    let agent_id = params
        .get("agent_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty());
    let (Some(session_id), Some(agent_id)) = (session_id, agent_id) else {
        return Response::error(
            id,
            wem_protocol::wire::jsonrpc::INVALID_PARAMS,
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
            id,
            wem_protocol::wire::jsonrpc::NOT_FOUND,
            format!("agent {agent_id} 不存在"),
        );
    };
    let mut snapshot = match state
        .daemon
        .session_manager
        .agent_snapshot(
            session_id,
            agent_id,
            params.get("cursor").and_then(Value::as_str),
            params
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_HISTORY_LIMIT) as usize,
        )
        .await
    {
        Ok(snapshot) => snapshot,
        Err(e) => return to_response(id, map_snapshot_error(e)),
    };
    let (watermark, replay, resumed) = resume_or_snapshot(
        &state.daemon.session_manager,
        session_id,
        agent_id,
        params.get("since"),
        &snapshot.stream_epoch,
        snapshot.last_seq,
    )
    .await;
    snapshot.resumed_from = resumed;
    let token = conn.closed.child_token();
    let key = format!("agent:{session_id}:{agent_id}");
    conn.subscriptions.replace(key, token.clone()).await;
    tokio::spawn(forward_agent_events(
        events,
        watermark,
        replay,
        session_id.to_string(),
        agent_id.to_string(),
        conn.sink.clone(),
        token,
    ));
    reply::success(id, snapshot)
}

/// agent.unsubscribe：停掉单个成员的转发。
pub(crate) async fn agent_unsubscribe(id: Id, params: &Value, conn: &Connection) -> Response {
    let session_id = params
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty());
    let agent_id = params
        .get("agent_id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty());
    let (Some(session_id), Some(agent_id)) = (session_id, agent_id) else {
        return Response::error(
            id,
            wem_protocol::wire::jsonrpc::INVALID_PARAMS,
            "agent.unsubscribe 需要 session_id 和 agent_id".to_string(),
        );
    };
    let cancelled = conn
        .subscriptions
        .cancel(&format!("agent:{session_id}:{agent_id}"))
        .await;
    reply::success(
        id,
        UnsubscribeAck {
            ok: true,
            cancelled,
        },
    )
}

// ─── 事件转发 ───────────────────────────────────────────────────

/// 订阅建立时刻的快照水位：epoch 相同且 seq 不超过水位的事件已经体现在快照里。
/// 订阅先于快照建立（快照不能丢窗口内的事件），转发时靠这个水位把「快照已包含」
/// 的那部分丢掉——顺序反过来是「先丢一段再补」，这里是「先接住再按水位去重」。
#[derive(Clone)]
struct SnapshotWatermark {
    epoch: String,
    seq: u64,
}

impl SnapshotWatermark {
    fn new(epoch: String, seq: u64) -> Self {
        Self { epoch, seq }
    }

    fn covers(&self, event: &AgentStreamEvent) -> bool {
        event.epoch == self.epoch && event.seq <= self.seq
    }
}

/// 单个 Agent 订阅的转发任务。
async fn forward_agent_events(
    mut events: broadcast::Receiver<AgentStreamEvent>,
    watermark: SnapshotWatermark,
    replay: Vec<AgentStreamEvent>,
    session_id: String,
    agent_id: String,
    sink: WsSink,
    closed: CancellationToken,
) {
    // 先把断线期间没看到的事件按序补上，再接实时流。两段之间不丢不重：订阅在取
    // 补发内容之前就建立了，重叠的那部分由水位挡掉
    for event in replay {
        if matches!(
            notify(&sink, notifications::AGENT_EVENT, &event).await,
            SendOutcome::Closed
        ) {
            return;
        }
    }
    loop {
        tokio::select! {
            received = events.recv() => match received {
                Ok(event) => {
                    if watermark.covers(&event) {
                        continue;
                    }
                    if matches!(
                        notify(&sink, notifications::AGENT_EVENT, &event).await,
                        SendOutcome::Closed
                    ) {
                        break;
                    }
                }
                // 丢帧不可静默跳过：客户端的流式文本、工具卡片会永久停在半截，
                // 而实时流不可回放（只有快照是全量）。这里把「重取状态」交给
                // 客户端：经 agent.error 这条既有通道告诉它重新打开会话
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(
                        %session_id,
                        %agent_id,
                        skipped,
                        "Agent 事件流落后，已丢弃事件，通知客户端重新同步"
                    );
                    let message = format!(
                        "实时事件流落后（已丢弃 {skipped} 条），界面可能与内核不一致；请重新打开会话以重新同步"
                    );
                    let complaint = AgentErrorNotification {
                        session_id: session_id.clone(),
                        error: message,
                    };
                    if matches!(
                        notify(&sink, notifications::AGENT_ERROR, &complaint).await,
                        SendOutcome::Closed
                    ) {
                        break;
                    }
                }
                Err(_) => break,
            },
            _ = closed.cancelled() => break,
        }
    }
}

async fn forward_session_metadata(
    mut changes: broadcast::Receiver<String>,
    sessions: Arc<SessionRegistry>,
    session_id: String,
    sink: WsSink,
    closed: CancellationToken,
) {
    loop {
        tokio::select! {
            received = changes.recv() => match received {
                Ok(changed) if changed == session_id => {
                    if !push_metadata(&sessions, &session_id, &sink).await {
                        break;
                    }
                }
                Ok(_) => continue,
                // 名册是「推全量」的事实：落后了直接补发当前投影，丢掉的那几条
                // 无需回放——客户端收到的是完整状态，不是增量
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(%session_id, skipped, "会话元数据订阅落后，补发当前快照");
                    if !push_metadata(&sessions, &session_id, &sink).await {
                        break;
                    }
                }
                Err(_) => break,
            },
            _ = closed.cancelled() => break,
        }
    }
}

/// 推一条当前会话元数据（全量投影：名册 + 队列 + 工具面代际）。
/// 返回 false = 连接已断，转发任务该退出
async fn push_metadata(sessions: &SessionRegistry, session_id: &str, sink: &WsSink) -> bool {
    let Some(session) = sessions.get_session(session_id) else {
        // 会话已不在内存：没有可推的内容，订阅继续等着（它可能被重新装载）
        return true;
    };
    let notification = session.metadata().await;
    !matches!(
        notify(sink, notifications::SESSION_METADATA, &notification).await,
        SendOutcome::Closed
    )
}

/// session.send 的启动端：成功即返回（事件经每连接的转发任务推送）；
/// 启动失败（busy / 重复请求等）以 agent.error 通知回发起连接。
pub(crate) async fn push_chat(
    runtime: Arc<SessionRegistry>,
    session_id: &str,
    message: String,
    request_id: Option<String>,
    delivery: Option<wem_protocol::wire::agent::run::DeliveryMode>,
    attachments: Vec<String>,
    sink: WsSink,
) {
    if let Err(e) = runtime
        .start_chat_stream(session_id, message, request_id, delivery, attachments)
        .await
    {
        // 面向用户的整句文案（不把内部枚举名甩出去）
        let msg = match e {
            wem_agent::agent::sessions::StartChatError::SessionNotFound => {
                "会话不存在（可能已被删除）".to_string()
            }
            wem_agent::agent::sessions::StartChatError::SessionBusy => {
                "上一轮还在执行，请等它结束或按 Ctrl+C 中断".to_string()
            }
            wem_agent::agent::sessions::StartChatError::DuplicateRequestId => {
                "重复的请求（相同 request_id 已处理）".to_string()
            }
            wem_agent::agent::sessions::StartChatError::EventLog(error) => {
                format!("对话记录写入失败：{error}")
            }
        };
        let _ = notify(
            &sink,
            notifications::AGENT_ERROR,
            &AgentErrorNotification {
                session_id: session_id.to_string(),
                error: msg,
            },
        )
        .await;
    }
}

// ─── 广播 ───────────────────────────────────────────────────────

/// 订阅知识库的变更，广播给所有活跃的连接（daemon 启动时启动一次）。
/// 变更只有一个来源，就是知识库（crate::knowledge）：接口处理完一次改动会发一条，
/// 监听扫出磁盘上的变化也会发一条。这里只做转发，不自己判断什么变了。
pub(crate) fn spawn_knowledge_broadcaster(
    knowledge: Arc<Knowledge>,
    connections: Arc<DashMap<usize, WsSink>>,
) {
    tokio::spawn(async move {
        let mut rx = knowledge.subscribe();
        loop {
            match rx.recv().await {
                Ok(event) => match event {
                    KnowledgeEvent::Changed { workspace, doc_id } => {
                        broadcast(
                            &connections,
                            notifications::DOCUMENT_CHANGED,
                            &DocumentChangeNotification { workspace, doc_id },
                        )
                        .await;
                    }
                    KnowledgeEvent::Deleted { workspace, doc_id } => {
                        broadcast(
                            &connections,
                            notifications::DOCUMENT_DELETED,
                            &DocumentChangeNotification { workspace, doc_id },
                        )
                        .await;
                    }
                    KnowledgeEvent::WorkspacesChanged => {
                        // 空载荷：没有字段可漂移，界面收到就重列一遍工作空间
                        broadcast(&connections, notifications::WORKSPACES_CHANGED, &json!({}))
                            .await;
                    }
                },
                // 落后是丢帧，不是关闭。丢掉的那几条只是说「这篇变了」，界面重新拉一次就对；
                // 但循环必须活着，退出会让知识库的推送在 daemon 的余生里静默消失
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, "知识库广播落后，丢弃部分帧后继续");
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

/// 广播 notification 给所有连接（先收集全部 sink 的副本，不拿着注册表的读锁去等写入）。
async fn broadcast<T: serde::Serialize>(
    connections: &DashMap<usize, WsSink>,
    method: &str,
    params: &T,
) {
    let sinks: Vec<WsSink> = connections
        .iter()
        .map(|entry| entry.value().clone())
        .collect();
    for sink in &sinks {
        let _ = notify(sink, method, params).await;
    }
}

#[cfg(test)]
mod tests {
    use super::{SnapshotWatermark, forward_agent_events, push_metadata};
    use tokio::sync::{broadcast, mpsc};
    use tokio_util::sync::CancellationToken;
    use wem_agent::agent::SessionRegistry;
    use wem_protocol::wire::agent::event::{AgentEvent, AgentStreamEvent};

    fn stream_event(epoch: &str, seq: u64) -> AgentStreamEvent {
        AgentStreamEvent {
            session_id: "s".into(),
            agent_id: "main".into(),
            epoch: epoch.into(),
            seq,
            event: AgentEvent::TextDelta {
                text: format!("t{seq}"),
            },
        }
    }

    /// 水位只覆盖「同 epoch 且 seq 不超过它」的事件：换号（重装/重连）之后
    /// 的序号从头开始，不能拿旧水位去吞新流的开头几条
    #[test]
    fn watermark_covers_same_epoch_up_to_seq() {
        let watermark = SnapshotWatermark::new("e1".into(), 2);
        assert!(watermark.covers(&stream_event("e1", 1)), "快照已包含");
        assert!(watermark.covers(&stream_event("e1", 2)), "边界含等号");
        assert!(
            !watermark.covers(&stream_event("e1", 3)),
            "快照之后的新事件"
        );
        assert!(
            !watermark.covers(&stream_event("e2", 1)),
            "新 epoch 从 1 重来"
        );
    }

    /// 订阅先于快照建立，所以「快照已包含」的事件会先堆在接收端里：
    /// 转发任务必须按水位把它们丢掉，否则客户端会把同一段文字渲染两遍
    #[tokio::test]
    async fn forward_drops_events_already_in_snapshot() {
        let (events_tx, events_rx) = broadcast::channel(8);
        let (sink, mut outbox) = mpsc::channel(8);
        let closed = CancellationToken::new();
        let task = tokio::spawn(forward_agent_events(
            events_rx,
            SnapshotWatermark::new("e1".into(), 2),
            Vec::new(),
            "s".into(),
            "main".into(),
            sink,
            closed.clone(),
        ));
        for seq in 1..=3 {
            events_tx.send(stream_event("e1", seq)).expect("通道开");
        }

        let frame = tokio::time::timeout(std::time::Duration::from_secs(2), outbox.recv())
            .await
            .expect("应有转发帧")
            .expect("通道开");
        let text = match frame {
            axum::extract::ws::Message::Text(text) => text.to_string(),
            _ => panic!("应为文本帧"),
        };
        let value: serde_json::Value = serde_json::from_str(&text).expect("JSON 帧");
        assert_eq!(
            value["method"],
            wem_protocol::wire::rpc::notifications::AGENT_EVENT
        );
        let forwarded: AgentStreamEvent =
            serde_json::from_value(value["params"].clone()).expect("事件可解码");
        assert_eq!(forwarded.seq, 3, "水位内的事件不转发");
        assert!(outbox.try_recv().is_err(), "被水位覆盖的事件不该再有帧");
        closed.cancel();
        let _ = task.await;
    }

    /// 从一帧通知里取出事件的序号
    fn frame_seq(frame: axum::extract::ws::Message) -> u64 {
        let axum::extract::ws::Message::Text(text) = frame else {
            panic!("应为文本帧");
        };
        let value: serde_json::Value = serde_json::from_str(text.as_str()).expect("JSON 帧");
        serde_json::from_value::<AgentStreamEvent>(value["params"].clone())
            .expect("事件可解码")
            .seq
    }

    /// 断线期间没看到的事件先按序补上，再接实时流。补发的最后一条就是水位：
    /// 实时流里和它重叠的那一条不再发一遍
    #[tokio::test]
    async fn forward_replays_missed_events_before_the_live_stream() {
        let (events_tx, events_rx) = broadcast::channel(8);
        let (sink, mut outbox) = mpsc::channel(8);
        let closed = CancellationToken::new();
        let task = tokio::spawn(forward_agent_events(
            events_rx,
            SnapshotWatermark::new("e1".into(), 2),
            vec![stream_event("e1", 1), stream_event("e1", 2)],
            "s".into(),
            "main".into(),
            sink,
            closed.clone(),
        ));
        events_tx.send(stream_event("e1", 2)).expect("通道开");
        events_tx.send(stream_event("e1", 3)).expect("通道开");

        let mut seen = Vec::new();
        for _ in 0..3 {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(2), outbox.recv())
                .await
                .expect("应有转发帧")
                .expect("通道开");
            seen.push(frame_seq(frame));
        }
        assert_eq!(seen, [1, 2, 3], "先补发 1、2，再转发实时的 3");
        assert!(outbox.try_recv().is_err(), "和补发重叠的那一条不该再发");
        closed.cancel();
        let _ = task.await;
    }

    /// 名册落后时的补偿是「重推全量」：客户端收到的是完整投影，不是增量
    #[tokio::test]
    async fn metadata_push_is_full_projection() {
        let sessions = SessionRegistry::new();
        let session_id = sessions
            .create_session(wem_protocol::wire::agent::config::AgentConfig::default())
            .expect("建会话");
        let (sink, mut outbox) = mpsc::channel(4);
        assert!(
            push_metadata(&sessions, &session_id, &sink).await,
            "推送应成功"
        );

        let frame = outbox.recv().await.expect("应有一帧");
        let text = match frame {
            axum::extract::ws::Message::Text(text) => text.to_string(),
            _ => panic!("应为文本帧"),
        };
        let value: serde_json::Value = serde_json::from_str(&text).expect("JSON 帧");
        assert_eq!(
            value["method"],
            wem_protocol::wire::rpc::notifications::SESSION_METADATA
        );
        let notification: wem_protocol::wire::agent::session::SessionMetadataNotification =
            serde_json::from_value(value["params"].clone()).expect("元数据可解码");
        assert_eq!(notification.session_id, session_id);
        assert!(
            !notification.roster.main_agent.id.is_empty(),
            "全量含主 agent 行"
        );
    }
}
