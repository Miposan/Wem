//! WS 连接处理 —— /ws 入口、消息循环、method 总路由与应答辅助
//!
//! 【数据流】客户端连上 → ws_handler upgrade → handle_socket 消息循环
//! （split 出 sink 共享给推送 task）→ 每条文本按 JSON-RPC 解析 → dispatch
//! 按 method 前缀路由到 agent_rpc / knowledge_rpc → 应答/错误映射。
//!
//! 并发收发：axum 0.8 的 WebSocket 是 Stream + Sink，用 split 拆成
//! sink（推送）+ stream（收请求），sink 用 Arc<Mutex> 共享给 agent.chat 推送 task。

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use dashmap::DashMap;
use futures::sink::SinkExt;
use futures::stream::StreamExt;
use serde_json::{Value, json};
use tokio::sync::{Mutex, broadcast, mpsc};
use tokio_util::sync::CancellationToken;

use crate::error::AppError;
use crate::knowledge::Knowledge;
use wem_agent::agent::SessionManager;
use wem_agent::agent::sessions::SnapshotError;
use wem_protocol::agent::event::AgentStreamEvent;

use super::{agent_rpc, audio_rpc, knowledge_rpc};
use crate::DaemonState;
use wem_protocol::jsonrpc::{Id, NotificationRef, Request, Response};

/// 每条连接只有一个 writer 持有真实 socket；其他任务只向这个有界队列投递。
pub(crate) type WsSink = mpsc::Sender<Message>;

const CONNECTION_OUTBOX: usize = 256;
/// agent.subscribe 缺省返回的历史条数（客户端不传 limit 时）
const DEFAULT_HISTORY_LIMIT: u64 = 100;

#[derive(Clone)]
struct ConnectionSubscriptions {
    entries: Arc<Mutex<HashMap<String, CancellationToken>>>,
}

impl ConnectionSubscriptions {
    fn new() -> Self {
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

/// /ws 共享状态：agent runtime + 知识库 + 活跃连接注册表
#[derive(Clone)]
pub(crate) struct WsState {
    pub daemon: Arc<DaemonState>,
    /// 知识库：一个工作空间和盯着它的监听，文档从这里读写
    pub knowledge: Arc<Knowledge>,
    pub connections: Arc<DashMap<usize, WsSink>>,
    pub next_conn_id: Arc<AtomicUsize>,
    /// 用户设置持久化（settings.get/set RPC；settings.json 在数据目录）
    pub settings: crate::settings::SettingsState,
}

// ─── socket 生命周期 ─────────────────────────────────────────────

/// /ws 入口。daemon 只监听 127.0.0.1——回环绑定是访问边界；另校验 Origin：
/// 浏览器发出的握手带自己的 Origin，页面脚本不能把它改成任意值，只允许本机来源；
/// 无 Origin 的 TUI / VSCode 扩展宿主等本机 Node 客户端放行。Electron 生产页
/// 由主进程把固定 /ws 的握手规范化成回环 HTTP 后再交给这里校验。
/// 挡的是「本机恶意网页连回环端口借 agent 执行命令」——WebSocket 不受同源限制
pub(crate) async fn ws_handler(
    ws: WebSocketUpgrade,
    headers: axum::http::HeaderMap,
    State(state): State<WsState>,
) -> axum::response::Response {
    if let Some(value) = headers.get(axum::http::header::ORIGIN) {
        let origin = value.to_str().unwrap_or("<invalid>");
        if value.to_str().is_err() || !origin_allowed(origin) {
            tracing::warn!(%origin, "WS 握手被拒：非本机来源");
            return axum::response::Response::builder()
                .status(axum::http::StatusCode::FORBIDDEN)
                .body(axum::body::Body::from("origin not allowed"))
                .unwrap_or_else(|_| axum::response::Response::new(axum::body::Body::empty()));
        }
    }
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

/// 允许的浏览器来源：仅结构化为回环 host 的 http(s)。
/// Electron 生产页的 file:// 由主进程规范化；VSCode webview 不直连 daemon。
fn origin_allowed(origin: &str) -> bool {
    let Ok(url) = url::Url::parse(origin) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    match url.host() {
        Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(host)) => host.is_loopback(),
        Some(url::Host::Ipv6(host)) => host.is_loopback(),
        _ => false,
    }
}

/// 消息循环：每个 Session/Agent 只有在客户端显式订阅后才建立转发任务。
async fn handle_socket(socket: WebSocket, state: WsState) {
    let (mut socket_sink, mut stream) = socket.split();
    let (sink, mut outbox) = mpsc::channel(CONNECTION_OUTBOX);
    let conn_id = state.next_conn_id.fetch_add(1, Ordering::Relaxed);
    state.connections.insert(conn_id, sink.clone());

    let closed = CancellationToken::new();
    let subscriptions = ConnectionSubscriptions::new();
    let writer_closed = closed.clone();
    tokio::spawn(async move {
        while let Some(message) = outbox.recv().await {
            if socket_sink.send(message).await.is_err() {
                break;
            }
        }
        writer_closed.cancel();
    });

    while let Some(msg) = stream.next().await {
        match msg {
            Ok(Message::Text(t)) => handle_text(&t, &state, &sink, &subscriptions, &closed).await,
            Ok(Message::Close(_)) | Err(_) => break,
            _ => continue,
        }
    }
    closed.cancel();
    state.connections.remove(&conn_id);
}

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
            notify(&sink, wem_protocol::rpc::notifications::AGENT_EVENT, &event).await,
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
                        notify(&sink, wem_protocol::rpc::notifications::AGENT_EVENT, &event)
                            .await,
                        SendOutcome::Closed
                    ) {
                        break;
                    }
                }
                // 丢帧不可静默跳过：客户端的流式文本、工具卡片会永久停在半截，
                // 而实时流不可回放（只有快照是全量）。这里把「重取状态」交给
                // 客户端：经 agent.error 这条既有通道告知，客户端才不会永远等下去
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
                    if matches!(
                        notify(
                            &sink,
                            wem_protocol::rpc::notifications::AGENT_ERROR,
                            &json!({ "session_id": &session_id, "error": message })
                        )
                        .await,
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
    sessions: Arc<SessionManager>,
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
async fn push_metadata(sessions: &SessionManager, session_id: &str, sink: &WsSink) -> bool {
    let Some(session) = sessions.get_session(session_id) else {
        // 会话已不在内存：没有可推的内容，订阅继续等着（它可能被重新装载）
        return true;
    };
    let notification = session.metadata().await;
    !matches!(
        notify(
            sink,
            wem_protocol::rpc::notifications::SESSION_METADATA,
            &notification
        )
        .await,
        SendOutcome::Closed
    )
}

async fn handle_text(
    text: &str,
    state: &WsState,
    sink: &WsSink,
    subscriptions: &ConnectionSubscriptions,
    closed: &CancellationToken,
) {
    let req: Request = match serde_json::from_str(text) {
        Ok(r) => r,
        Err(e) => {
            reply(
                sink,
                Response::error(
                    Id::Num(0),
                    wem_protocol::jsonrpc::PARSE_ERROR,
                    format!("JSON 解析失败: {e}"),
                ),
            )
            .await;
            return;
        }
    };
    let resp = if req.method == wem_protocol::rpc::methods::SESSION_SUBSCRIBE {
        let session_id = req
            .params
            .get("session_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty());
        match session_id {
            Some(session_id) => {
                // 先订阅、再取快照。反过来的话，两步之间产生的事件既不在快照里、
                // 也没人接住，永久丢失（界面停在半截消息）。订阅先到手后，快照之前
                // 的事件先堆在接收端，随后按快照水位去重。
                let Some(metadata) = state
                    .daemon
                    .session_manager
                    .subscribe_session_metadata(session_id)
                    .await
                else {
                    return reply(
                        sink,
                        Response::error(
                            req.id,
                            wem_protocol::jsonrpc::NOT_FOUND,
                            format!("session {session_id} 不存在"),
                        ),
                    )
                    .await;
                };
                let Some(events) = state
                    .daemon
                    .session_manager
                    .subscribe_agent_events(session_id, wem_protocol::agent::config::MAIN_AGENT_ID)
                    .await
                else {
                    return reply(
                        sink,
                        Response::error(
                            req.id,
                            wem_protocol::jsonrpc::NOT_FOUND,
                            format!("session {session_id} 的主 Agent 不存在"),
                        ),
                    )
                    .await;
                };
                let mut snapshot = match state
                    .daemon
                    .session_manager
                    .session_snapshot(session_id)
                    .await
                {
                    Ok(snapshot) => snapshot,
                    Err(e) => {
                        return reply(sink, app_error_to_response(req.id, map_snapshot_error(e)))
                            .await;
                    }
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
            None => Response::error(
                req.id,
                wem_protocol::jsonrpc::INVALID_PARAMS,
                "session.subscribe 需要 session_id".to_string(),
            ),
        }
    } else if req.method == wem_protocol::rpc::methods::SESSION_UNSUBSCRIBE {
        let session_id = req
            .params
            .get("session_id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty());
        match session_id {
            Some(session_id) => {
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
            None => Response::error(
                req.id,
                wem_protocol::jsonrpc::INVALID_PARAMS,
                "session.unsubscribe 需要 session_id".to_string(),
            ),
        }
    } else if req.method == wem_protocol::rpc::methods::AGENT_SUBSCRIBE {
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
        match (session_id, agent_id) {
            (Some(session_id), Some(agent_id)) => {
                // 先订阅、再取快照（同 session.subscribe：窗口内的事件不能丢）
                let events = state
                    .daemon
                    .session_manager
                    .subscribe_agent_events(session_id, agent_id)
                    .await;
                let Some(events) = events else {
                    return reply(
                        sink,
                        Response::error(
                            req.id,
                            wem_protocol::jsonrpc::NOT_FOUND,
                            format!("agent {agent_id} 不存在"),
                        ),
                    )
                    .await;
                };
                let snapshot = state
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
                    .await;
                let mut snapshot = match snapshot {
                    Ok(snapshot) => snapshot,
                    Err(e) => {
                        return reply(sink, app_error_to_response(req.id, map_snapshot_error(e)))
                            .await;
                    }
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
            _ => Response::error(
                req.id,
                wem_protocol::jsonrpc::INVALID_PARAMS,
                "agent.subscribe 需要 session_id 和 agent_id".to_string(),
            ),
        }
    } else if req.method == wem_protocol::rpc::methods::AGENT_UNSUBSCRIBE {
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
        match (session_id, agent_id) {
            (Some(session_id), Some(agent_id)) => {
                let cancelled = subscriptions
                    .cancel(&format!("agent:{session_id}:{agent_id}"))
                    .await;
                Response::success(req.id, json!({ "ok": true, "cancelled": cancelled }))
            }
            _ => Response::error(
                req.id,
                wem_protocol::jsonrpc::INVALID_PARAMS,
                "agent.unsubscribe 需要 session_id 和 agent_id".to_string(),
            ),
        }
    } else {
        dispatch(&req, state, sink).await
    };
    reply(sink, resp).await;
}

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
async fn dispatch(req: &Request, state: &WsState, sink: &WsSink) -> Response {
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

// ─── 配置 api_key 打码与还原（agent.config / audio.config 共用）──

/// api_key 打码：非空则换成 *** + 尾 4 位（原文不发给任何客户端）
pub(crate) fn mask_api_key(v: &mut Value) {
    if let Some(k) = v.as_str()
        && !k.is_empty()
    {
        let tail: String = k
            .chars()
            .rev()
            .take(4)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        *v = Value::String(format!("{}{tail}", wem_protocol::config::MASKED_KEY_PREFIX));
    }
}

/// 写回时还原：打码值（*** 开头）换回旧值，空串清掉（表单清空语义）。
/// old_section 是保存前的配置段（agent 或 audio），内部取其 providers
pub(crate) fn restore_api_keys(new_providers: &mut [Value], old_section: &Value) {
    let old_list = old_section.get("providers").and_then(|p| p.as_array());
    for p in new_providers.iter_mut() {
        let Some(id) = p.get("id").and_then(|i| i.as_str()).map(str::to_string) else {
            continue;
        };
        match p.get("api_key").and_then(|k| k.as_str()) {
            Some(k) if wem_protocol::config::is_masked_key(k) => {
                let old_key = old_list
                    .and_then(|arr| {
                        arr.iter()
                            .find(|op| op.get("id").and_then(|i| i.as_str()) == Some(id.as_str()))
                    })
                    .and_then(|op| op.get("api_key").cloned())
                    .unwrap_or(Value::Null);
                p["api_key"] = old_key;
            }
            Some("") => {
                p["api_key"] = Value::Null;
            }
            _ => {}
        }
    }
}

// ─── 序列化 / 应答辅助 ──────────────────────────────────────────

pub(crate) fn decode<T: serde::de::DeserializeOwned>(params: &Value) -> Result<T, AppError> {
    // 零拷贝：&Value 本身实现 Deserializer，不复制整棵参数树
    //（audio.transcribe 的 audio_b64 上限 10 MB，clone 会多一份完整副本）
    T::deserialize(params).map_err(|e| AppError::BadRequest(format!("参数错误: {e}")))
}

/// URL-safe 与标准两种字母表都接受（客户端实现自由）。音频和资源都用它解。
pub(crate) fn decode_base64(text: &str) -> Result<Vec<u8>, base64::DecodeError> {
    use base64::Engine;
    if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(text) {
        return Ok(bytes);
    }
    base64::engine::general_purpose::URL_SAFE.decode(text)
}

pub(crate) fn to_value<T: serde::Serialize>(v: T) -> Result<Value, AppError> {
    serde_json::to_value(v).map_err(|e| AppError::Internal(format!("序列化失败: {e}")))
}

fn app_error_to_response(id: Id, e: AppError) -> Response {
    let (code, msg) = match &e {
        AppError::BadRequest(m) => (wem_protocol::jsonrpc::INVALID_PARAMS, m.clone()),
        AppError::NotFound(m) => (wem_protocol::jsonrpc::NOT_FOUND, format!("未找到: {m}")),
        AppError::VersionConflict(m) => (
            wem_protocol::jsonrpc::VERSION_CONFLICT,
            format!("{m} 在你读过之后被别人改过了，重读之后再改"),
        ),
        AppError::NotInitialized(m) => (wem_protocol::jsonrpc::NOT_INITIALIZED, m.clone()),
        AppError::MethodNotFound(m) => (wem_protocol::jsonrpc::METHOD_NOT_FOUND, m.clone()),
        AppError::Internal(m) => (wem_protocol::jsonrpc::INTERNAL_ERROR, m.clone()),
    };
    Response::error(id, code, msg)
}

/// 读模型查询失败 → AppError（会话域错误枚举在本层翻译成 RPC 语义）。
/// agent_rpc 的 `?` 链与订阅接口手写应答共用这一份映射
pub(crate) fn map_snapshot_error(e: SnapshotError) -> AppError {
    match e {
        SnapshotError::NotFound(m) => AppError::NotFound(m),
        SnapshotError::Storage(m) => AppError::Internal(m),
    }
}

async fn reply(sink: &WsSink, resp: Response) {
    let text = serde_json::to_string(&resp).unwrap_or_else(|_| {
        r#"{"jsonrpc":"2.0","id":0,"error":{"code":-32603,"message":"响应序列化失败"}}"#.to_string()
    });
    let _ = sink.send(Message::Text(text.into())).await;
}

pub(crate) async fn notify<T: serde::Serialize>(
    sink: &WsSink,
    method: &str,
    params: &T,
) -> SendOutcome {
    // 一次序列化：参数直接内联进通知（此前先 to_value 建 Value 树、再
    // to_string 遍历它——每条通知每连接两遍分配）
    let text = serde_json::to_string(&NotificationRef::new(method, params)).unwrap_or_default();
    // 队列满时等待而不是丢帧：AGENT_EVENT 是增量流，丢一条 = 客户端状态
    // 永久残缺（流式文本截断、工具卡停在半截），而客户端无从察觉。等待把
    // 压力留给本连接自己的转发任务，广播随即落到 RecvError::Lagged——那条
    // 路径已带显式的「重取状态」通知，这是唯一允许的丢数据点。全状态类
    // 通知（metadata）同样安全：它幂等，慢客户端只是晚一点看到
    match sink.send(Message::Text(text.into())).await {
        Ok(()) => SendOutcome::Sent,
        // 写端关闭 = 连接没了：转发任务可以退出
        Err(_) => SendOutcome::Closed,
    }
}

/// 一次推送的结果：送达 / 连接已断（终止转发任务）
pub(crate) enum SendOutcome {
    Sent,
    Closed,
}

// ─── 流式推送 ────────────────────────────────────────────────────

/// session.send 启动 loop：成功即返回（事件经每连接的转发任务推送）；
/// 启动失败（busy/重复请求等）以 agent.error 通知回发起连接。
pub(crate) async fn push_chat(
    runtime: Arc<SessionManager>,
    session_id: &str,
    message: String,
    request_id: Option<String>,
    delivery: Option<wem_protocol::agent::run::DeliveryMode>,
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
            wem_protocol::rpc::notifications::AGENT_ERROR,
            &json!({ "session_id": session_id, "error": msg }),
        )
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::{
        SnapshotWatermark, forward_agent_events, namespace_of, origin_allowed, push_metadata,
    };
    use tokio::sync::{broadcast, mpsc};
    use tokio_util::sync::CancellationToken;
    use wem_agent::agent::SessionManager;
    use wem_protocol::agent::event::AgentEvent;
    use wem_protocol::agent::event::AgentStreamEvent;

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

    /// Origin 只放行结构化解析后的回环 http(s) host。
    #[test]
    fn origin_gate() {
        assert!(origin_allowed("http://localhost:5173"));
        assert!(origin_allowed("http://127.0.0.1:8080"));
        assert!(origin_allowed("https://[::1]:6809"));
        assert!(origin_allowed("http://127.0.0.2:6809"));
        assert!(!origin_allowed("file://"));
        assert!(!origin_allowed("vscode-webview://abc"));
        assert!(!origin_allowed("https://localhost.evil.com"));
        assert!(!origin_allowed("https://evil.com"));
        assert!(!origin_allowed("http://192.168.1.10:6809"));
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
            wem_protocol::rpc::notifications::AGENT_EVENT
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
        let sessions = SessionManager::new();
        let session_id = sessions
            .create_session(wem_protocol::agent::config::AgentConfig::default())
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
            wem_protocol::rpc::notifications::SESSION_METADATA
        );
        let notification: wem_protocol::agent::session::SessionMetadataNotification =
            serde_json::from_value(value["params"].clone()).expect("元数据可解码");
        assert_eq!(notification.session_id, session_id);
        assert!(
            !notification.roster.main_agent.id.is_empty(),
            "全量含主 agent 行"
        );
    }
}
