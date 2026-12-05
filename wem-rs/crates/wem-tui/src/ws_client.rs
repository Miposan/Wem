//! AgentClient — CLI 连 daemon 的 WebSocket JSON-RPC 客户端
//!
//! CLI（wem-tui）走这里连 daemon 的 /ws，不再进程内直连 wem-core。
//! 与桌面端（wem-web 的 ws.ts）走同一条协议，共享同一个 daemon 的运行态。
//!
//! 结构：
//! - 通用 AgentClient::rpc：发 JSON-RPC 请求，按 id 匹配响应
//! - AgentClient::subscribe_events：订阅 agent.event notification（转成 broadcast）
//! - 业务方法：agent（session/chat/model/stats）
//! - 订阅归连接：daemon 侧为这条连接订过的每个会话各留一条转发，直到有人退订。
//!   焦点换会话、回到启动页时退掉上一个（session.unsubscribe / agent.unsubscribe）；
//!   断线不用管，订阅随连接销毁，重连只重订焦点会话
//!
//! 事件流：后端 agent.chat 立即返回 ok，随后每个 AgentEvent 通过 agent.event
//! notification 推送，这里转成 broadcast::Sender<AgentEvent>，App 的 agent_rx 逻辑复用。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::{Mutex, broadcast, oneshot};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use super::daemon_api::{DaemonApi, SessionLoadError};
use wem_protocol::wire::agent::event::AgentEvent;
use wem_protocol::wire::agent::event::AgentStreamEvent;
use wem_protocol::wire::agent::permission::ApprovalDecision;
use wem_protocol::wire::agent::rewind::RewindPointsResponse;
use wem_protocol::wire::agent::session::{
    AgentErrorNotification, CreateSessionRequest, SessionMetadataNotification, SessionRoster,
    SessionSnapshot, SessionSummary,
};
use wem_protocol::wire::agent::snapshot::{AgentHistoryPage, TaskOutputResult};

use wem_protocol::wire::agent::stats::StatsSnapshot;

/// 写端类型（split 出的 sink 半边，Mutex 共享给并发 rpc）。
type WsWrite = futures_util::stream::SplitSink<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    WsMessage,
>;
/// 读端类型（每次连接产生一个，读 task 独占）
type WsRead = futures_util::stream::SplitStream<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
>;

/// daemon 的 JSON-RPC 客户端（连 /ws，断线自动重连）
/// rpc 响应通道（后台读 task resolve pending 时用）
type PendingRpc = oneshot::Sender<Result<Value, RpcFailure>>;

#[derive(Debug, Clone)]
enum RpcFailure {
    Offline(String),
    Disconnected,
    Timeout { method: String, seconds: u64 },
    Rpc { code: i64, message: String },
    Protocol(String),
}

impl std::fmt::Display for RpcFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Offline(message) => f.write_str(message),
            Self::Disconnected => f.write_str("连接已断开"),
            Self::Timeout { method, seconds } => {
                write!(f, "请求超时（{seconds}s）：{method}")
            }
            Self::Rpc { message, .. } => f.write_str(message),
            Self::Protocol(message) => f.write_str(message),
        }
    }
}

/// 一条在断线期间发出、等着重连的请求
struct QueuedRpc {
    id: u64,
    method: String,
    params: Value,
    tx: PendingRpc,
}

/// 断线重连退避区间（1s 起步、翻倍增长、10s 封顶；重连成功重置）
const RECONNECT_BASE: Duration = Duration::from_secs(1);
const RECONNECT_MAX: Duration = Duration::from_secs(10);
/// 读空闲判定窗口（连续 2 个窗口无任何消息 = 连接判死，主动断开重连；
/// 正常时 keepalive 的 ping/pong 会让每个窗口都有流量）
const IDLE_WINDOW: Duration = Duration::from_secs(30);
/// 单帧发送超时：写锁跨网络 await 持有，对端不读时 TCP 重试可达分钟级——
/// 超时即放弃本帧，避免一个卡死的发送阻塞所有并发 rpc
const SEND_TIMEOUT: Duration = Duration::from_secs(5);

/// 断线期间攒着的请求最多等多久：盖过重连退避最坏的几轮，还等不到就报错
const QUEUE_WAIT: Duration = Duration::from_secs(15);
/// 攒的条数上限：断线太久时队列不能无限长
const QUEUE_MAX: usize = 200;

/// 重连后重新订阅，等答复最多等多久
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// 等一条请求的答复最多等多久：daemon 侧某个 handler 卡住时不能把调用方永久
/// 挂起。TUI 后台总线据此把慢请求收敛为一条迟到错误，UI 线程照常响应
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);

/// 连接共享态（跨重连存活：事件 broadcast 不断流重建，App 的 rx 不失效）
struct ConnState {
    url: String,
    write: Arc<Mutex<Option<WsWrite>>>,
    /// rpc 进行中：id → oneshot（后台读 task 收到响应时 resolve）
    pending: Arc<Mutex<HashMap<u64, PendingRpc>>>,
    /// 断线期间发出的请求，连上后按先后发出。在途的不进这里：它可能已经被
    /// daemon 执行、只是答复没送到，重发会把同一件事做两遍，所以断开时照旧判失败
    queued: Mutex<Vec<QueuedRpc>>,
    next_id: AtomicU64,
    /// agent.event notification → broadcast（App 的 agent_rx 数据源；只放主 agent 事件）
    events_tx: broadcast::Sender<AgentEvent>,
    /// 子 agent 事件（agent_id → 事件）→ broadcast（App 的子 agent 观察数据源）
    sub_events_tx: broadcast::Sender<(String, AgentEvent)>,
    /// Session 元数据推送 → roster broadcast
    roster_tx: broadcast::Sender<(String, SessionRoster)>,
    /// 当前观察的会话：读循环按它过滤事件，焦点换人时上一个会话的订阅随之退掉。
    /// 同步锁：读路径在 async 读 task 里但无 await
    focus: std::sync::RwLock<Option<String>>,
    /// 焦点会话里已订阅的子 agent（去重集合）。名册推送是全量的——若每次推送都
    /// 重订阅全部成员，daemon 侧转发任务会被反复取消重建（窗口期事件丢失），且
    /// N 个 RPC 挤同一把写锁拖慢所有请求：多 agent 时表现为界面卡顿。
    /// 同步锁：与 focus 同一把逻辑锁里改，没有 await
    subscribed_agents: std::sync::Mutex<HashSet<String>>,
    /// 最近一次名册里的子 agent id（重连后按它重订阅——旧连接的订阅随
    /// 连接销毁，不重订就再也收不到子 agent 事件）。只记焦点会话的
    roster_agents: std::sync::Mutex<Vec<String>>,
    /// 主 agent 的事件看到第几条了（纪元，序号）。断线重连时带上它，内核从下一条
    /// 接着补。同步锁：读循环里写，没有 await
    cursor: std::sync::RwLock<Option<(String, u64)>>,
    /// 连接健康标志（header 状态点数据源）
    connected: AtomicBool,
}

impl ConnState {
    /// write 为 None 表示还没连上（测试也用它：只测分发，不开 socket）
    fn new(url: String, write: Option<WsWrite>) -> Arc<Self> {
        Arc::new(Self {
            url,
            write: Arc::new(Mutex::new(write)),
            pending: Arc::new(Mutex::new(HashMap::new())),
            queued: Mutex::new(Vec::new()),
            next_id: AtomicU64::new(1),
            events_tx: broadcast::channel::<AgentEvent>(256).0,
            sub_events_tx: broadcast::channel::<(String, AgentEvent)>(256).0,
            roster_tx: broadcast::channel::<(String, SessionRoster)>(64).0,
            focus: std::sync::RwLock::new(None),
            subscribed_agents: std::sync::Mutex::new(HashSet::new()),
            roster_agents: std::sync::Mutex::new(Vec::new()),
            cursor: std::sync::RwLock::new(None),
            connected: AtomicBool::new(true),
        })
    }
}

#[derive(Clone)]
pub struct AgentClient {
    state: Arc<ConnState>,
}

impl AgentClient {
    /// 连 daemon 的 /ws，启动监督循环（读分发 + 断线重连 + keepalive）。
    pub async fn connect(url: &str) -> Result<Self, String> {
        let (ws, _) = connect_async(url).await.map_err(|e| e.to_string())?;
        let (write, read) = ws.split();
        let state = ConnState::new(url.to_string(), Some(write));

        tokio::spawn(supervise(state.clone(), read));
        tokio::spawn(keepalive(state.clone()));

        Ok(Self { state })
    }

    /// 发 JSON-RPC 请求，返回反序列化后的结果。
    async fn rpc<T: DeserializeOwned>(&self, method: &str, params: Value) -> Result<T, String> {
        let value = call(&self.state, method, params)
            .await
            .map_err(|error| error.to_string())?;
        serde_json::from_value(value).map_err(|e| e.to_string())
    }
}

// ─── 连接监督（读分发 + 断线重连）────────────────────────────

/// 监督循环：读当前连接 → 断开后指数退避重连 → 再读。连接态与 pending 的
/// 生命周期转换都在这里（断开 = 失败全部 pending + 标记失联；攒着的请求不动）。
async fn supervise(state: Arc<ConnState>, first_read: WsRead) {
    let mut read = Some(first_read);
    loop {
        if let Some(r) = read.take() {
            run_read(&state, r).await; // 返回 = 连接断
        }
        // ── 断开处理 ──
        state.connected.store(false, Ordering::Relaxed);
        let mut pending = state.pending.lock().await;
        for (_, tx) in pending.drain() {
            let _ = tx.send(Err(RpcFailure::Disconnected));
        }
        drop(pending);

        // ── 重连（退避）──
        let mut delay = RECONNECT_BASE;
        loop {
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(RECONNECT_MAX);
            if let Ok((ws, _)) = connect_async(state.url.as_str()).await {
                let (write, r) = ws.split();
                *state.write.lock().await = Some(write);
                state.connected.store(true, Ordering::Relaxed);
                let focus = state
                    .focus
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                if let Some(session_id) = focus {
                    resubscribe_focus(&state, &session_id).await;
                    // 旧连接的 per-connection 订阅随连接销毁：按最近名册把
                    // 子 agent 订阅重新建立（订阅集合清零重来）
                    let agents = state
                        .roster_agents
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    let mut known = state
                        .subscribed_agents
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    known.clear();
                    for agent_id in agents {
                        known.insert(agent_id.clone());
                        spawn_agent_subscription(&state, &session_id, &agent_id);
                    }
                }
                flush_queued(&state).await;
                read = Some(r);
                break;
            }
        }
    }
}

/// 单次连接的读循环：response 匹配 pending、notification 转事件。
/// 空闲窗口计数：连续 IDLE_WINDOW×2 无消息（含 pong）判死退出，触发重连。
async fn run_read(state: &Arc<ConnState>, mut read: WsRead) {
    let mut idle_rounds = 0u32;
    loop {
        let msg = match tokio::time::timeout(IDLE_WINDOW, read.next()).await {
            Err(_) => {
                idle_rounds += 1;
                if idle_rounds >= 2 {
                    return; // keepalive 的 ping 也没唤起响应：连接判死
                }
                continue;
            }
            Ok(None) | Ok(Some(Err(_))) => return,
            Ok(Some(Ok(m))) => m,
        };
        idle_rounds = 0;

        let text = match msg {
            WsMessage::Text(t) => t,
            WsMessage::Close(_) => return,
            _ => continue,
        };
        let mut v: Value = match serde_json::from_str(&text) {
            Ok(v) => v,
            Err(_) => continue,
        };
        // 响应：有 id 且无 method
        if let Some(id) = v.get("id").and_then(|i| i.as_u64()) {
            if v.get("method").is_none()
                && let Some(tx) = state.pending.lock().await.remove(&id)
            {
                if let Some(error) = v.get("error") {
                    let code = error
                        .get("code")
                        .and_then(Value::as_i64)
                        .unwrap_or(wem_protocol::wire::jsonrpc::INTERNAL_ERROR);
                    let message = error
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("daemon 返回错误");
                    let _ = tx.send(Err(RpcFailure::Rpc {
                        code,
                        message: message.to_string(),
                    }));
                } else {
                    let _ = tx.send(Ok(v.get("result").cloned().unwrap_or(Value::Null)));
                }
            }
        }
        // notification：有 method。params 先 take（拿到 owned 值，借用随即
        // 结束），method 再取 &str——它只和几个字面量比较，热路径上每条通知
        // 都新建一个 String 是白给
        else if let Some(params) = v.get_mut("params").map(serde_json::Value::take)
            && let Some(method) = v.get("method").and_then(|m| m.as_str())
        {
            dispatch_notification(state, method, params).await;
        }
    }
}

/// 一条 notification 的去向。daemon 把这条连接订过的会话的事件都推过来，所以
/// 先按 session_id 认焦点会话，再按 agent_id 分主从——只按 agent_id 分，订过的
/// 每个会话的主 agent 事件都会并进当前视图
async fn dispatch_notification(state: &Arc<ConnState>, method: &str, params: Value) {
    let focused = state
        .focus
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    match method {
        wem_protocol::wire::rpc::notifications::AGENT_ERROR => {
            let Ok(n) = serde_json::from_value::<AgentErrorNotification>(params) else {
                return;
            };
            if focused.as_deref() == Some(n.session_id.as_str()) {
                let _ = state.events_tx.send(AgentEvent::Error { message: n.error });
            }
        }
        wem_protocol::wire::rpc::notifications::SESSION_METADATA => {
            let Ok(n) = serde_json::from_value::<SessionMetadataNotification>(params) else {
                return;
            };
            // 名册驱动的子 agent 订阅只跟当前观察的会话——否则会把别的会话的
            // 子 agent 也订进来（观察流/条上出幽灵成员）；别的会话的名册照旧转给 roster 广播
            if focused.as_deref() != Some(n.session_id.as_str()) {
                let _ = state.roster_tx.send((n.session_id, n.roster));
                return;
            }
            sync_agent_subscriptions(state, &n.session_id, &n.roster).await;
            let _ = state.roster_tx.send((n.session_id, n.roster));
        }
        wem_protocol::wire::rpc::notifications::AGENT_EVENT => {
            let Ok(n) = serde_json::from_value::<AgentStreamEvent>(params) else {
                return;
            };
            if focused.as_deref() != Some(n.session_id.as_str()) {
                return;
            }
            if n.agent_id == wem_protocol::wire::agent::kind::MAIN_AGENT_ID {
                // 记下看到第几条了：断线重连时带上它，内核从下一条接着补
                *state.cursor.write().unwrap_or_else(|e| e.into_inner()) =
                    Some((n.epoch.clone(), n.seq));
                let _ = state.events_tx.send(n.event);
            } else {
                let _ = state.sub_events_tx.send((n.agent_id, n.event));
            }
        }
        _ => {}
    }
}

/// 名册推全量，子 agent 的订阅按它对齐：新出现的订一次、消失的退一次（去重集合）
async fn sync_agent_subscriptions(
    state: &Arc<ConnState>,
    session_id: &str,
    roster: &SessionRoster,
) {
    let agent_ids: Vec<String> = roster.sub_agents.iter().map(|a| a.id.clone()).collect();
    *state
        .roster_agents
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = agent_ids.clone();
    let (fresh, gone) = {
        let mut known = state
            .subscribed_agents
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let in_roster = |id: &String| agent_ids.iter().any(|a| a == id);
        let gone: Vec<String> = known.iter().filter(|id| !in_roster(id)).cloned().collect();
        known.retain(in_roster);
        let fresh: Vec<String> = agent_ids
            .iter()
            .filter(|id| known.insert((*id).clone()))
            .cloned()
            .collect();
        (fresh, gone)
    };
    for agent_id in gone {
        spawn_agent_unsubscription(state, session_id, &agent_id);
    }
    for agent_id in fresh {
        spawn_agent_subscription(state, session_id, &agent_id);
    }
}

/// 把断线期间攒下的请求按先后发出。没连上就一条不动，留给下一次重连。
/// 发不出去的那一条当场报错，不留在队列里
async fn flush_queued(state: &Arc<ConnState>) {
    let queued = {
        if state.write.lock().await.is_none() {
            return;
        }
        std::mem::take(&mut *state.queued.lock().await)
    };
    for queued in queued {
        send_request(state, queued.id, &queued.method, queued.params, queued.tx).await;
    }
}

/// 发一条请求，等它的答复。所有要等答复的请求都从这里走：连着就发；没连上就
/// 攒到连上再发。断线那一刻已经在途的请求不归这里，它们照旧判失败
async fn call(state: &Arc<ConnState>, method: &str, params: Value) -> Result<Value, RpcFailure> {
    let id = state.next_id.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = oneshot::channel();
    if state.write.lock().await.is_none() {
        return wait_in_queue(state, id, method, params, tx, rx).await;
    }
    send_request(state, id, method, params, tx).await;
    await_reply(state, id, rx, method, RESPONSE_TIMEOUT).await
}

/// 没连上：这条请求攒着，连上后发出，这里等它的答复。攒满了、或者等太久，就报错
async fn wait_in_queue(
    state: &Arc<ConnState>,
    id: u64,
    method: &str,
    params: Value,
    tx: PendingRpc,
    rx: oneshot::Receiver<Result<Value, RpcFailure>>,
) -> Result<Value, RpcFailure> {
    {
        let mut queue = state.queued.lock().await;
        if queue.len() >= QUEUE_MAX {
            return Err(RpcFailure::Offline("未连接 daemon（重连中）".to_string()));
        }
        queue.push(QueuedRpc {
            id,
            method: method.to_string(),
            params,
            tx,
        });
    }
    // 放进去的这一刻可能刚好连上了：连上了就立刻发，不等下一次重连
    flush_queued(state).await;
    match tokio::time::timeout(QUEUE_WAIT, rx).await {
        Ok(result) => {
            result.unwrap_or_else(|_| Err(RpcFailure::Protocol("rpc 通道关闭".to_string())))
        }
        Err(_) => {
            state.queued.lock().await.retain(|queued| queued.id != id);
            Err(RpcFailure::Offline("等待重连超时".to_string()))
        }
    }
}

/// 等一条已发出的请求的答复。等不到就撤掉登记，迟到的答复才不会被当成没人要的
async fn await_reply(
    state: &Arc<ConnState>,
    id: u64,
    rx: oneshot::Receiver<Result<Value, RpcFailure>>,
    what: &str,
    limit: Duration,
) -> Result<Value, RpcFailure> {
    match tokio::time::timeout(limit, rx).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err(RpcFailure::Protocol("rpc 通道关闭".to_string())),
        Err(_) => {
            state.pending.lock().await.remove(&id);
            Err(RpcFailure::Timeout {
                method: what.to_string(),
                seconds: limit.as_secs(),
            })
        }
    }
}

/// 登记一条请求并把它发出去。等待方一定会收到结果：要么是之后的答复，要么是
/// 发不出去的原因。不等答复，所以重连后的订阅也能用
async fn send_request(
    state: &Arc<ConnState>,
    id: u64,
    method: &str,
    params: Value,
    tx: PendingRpc,
) {
    // 先登记再发：答复可能立刻就到，登记晚了读循环认不出这条 id
    state.pending.lock().await.insert(id, tx);
    let request = wem_protocol::wire::jsonrpc::Request::new(
        wem_protocol::wire::jsonrpc::Id::Num(id as i64),
        method,
        params,
    );
    // 请求里只有字符串、数字和 JSON 值，序列化不会失败；真失败了发出去的是空文本，
    // 对端会回一条解析错误，等待方照样有结果
    let text = serde_json::to_string(&request).unwrap_or_default();
    if let Err(e) = send_frame(state, text).await
        && let Some(tx) = state.pending.lock().await.remove(&id)
    {
        let _ = tx.send(Err(e));
    }
}

/// 发一帧，受 SEND_TIMEOUT 保护：写锁是全局串行点，一个卡死的发送会冻结所有后续
/// 请求（见 keepalive 注释）。没连上交回「未连接」
async fn send_frame(state: &Arc<ConnState>, text: String) -> Result<(), RpcFailure> {
    let mut write = state.write.lock().await;
    match write.as_mut() {
        None => Err(RpcFailure::Offline("未连接 daemon（重连中）".to_string())),
        Some(sink) => {
            match tokio::time::timeout(SEND_TIMEOUT, sink.send(WsMessage::Text(text.into()))).await
            {
                Ok(Ok(())) => Ok(()),
                Ok(Err(e)) => Err(RpcFailure::Protocol(format!("rpc 发送失败: {e}"))),
                Err(_) => Err(RpcFailure::Protocol("rpc 发送超时".to_string())),
            }
        }
    }
}

/// 重连后重新订阅焦点会话。请求当场发出，要排在攒着的请求前面；答复另起一个
/// 任务等：读循环要等监督循环把这一棒交出去才开始跑，在这里等就是死等
async fn resubscribe_focus(state: &Arc<ConnState>, session_id: &str) {
    let cursor = state
        .cursor
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let mut params = json!({ "session_id": session_id });
    if let Some((epoch, seq)) = &cursor {
        params["since"] = json!({ "epoch": epoch, "seq": seq });
    }
    let id = state.next_id.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = oneshot::channel();
    send_request(
        state,
        id,
        wem_protocol::wire::rpc::methods::SESSION_SUBSCRIBE,
        params,
        tx,
    )
    .await;
    let state = state.clone();
    tokio::spawn(async move {
        let Ok(reply) = await_reply(&state, id, rx, "重新订阅", REPLY_TIMEOUT).await else {
            return;
        };
        let resumed = reply
            .get("main_agent")
            .and_then(|main| main.get("resumed_from"));
        // 续传不上（内核重启过，或者隔得太久），断线期间的事件就补不回来了：
        // 照「事件流落后」的既有做法告诉界面，让用户重新打开会话来同步
        if cursor.is_some() && resumed.is_none() {
            let _ = state.events_tx.send(AgentEvent::Error {
                message: "断线期间的内容补不回来（内核重启过，或者隔得太久），重新打开会话可以同步"
                    .to_string(),
            });
        }
    });
}

/// 发送不需要等待应答的请求（订阅的增减都走这里）。不登记 pending：答复来了
/// 读循环认不出 id，直接丢弃
async fn send_fire_and_forget(state: &Arc<ConnState>, method: &str, params: Value) {
    let id = state.next_id.fetch_add(1, Ordering::Relaxed);
    let request = wem_protocol::wire::jsonrpc::Request::new(
        wem_protocol::wire::jsonrpc::Id::Num(id as i64),
        method,
        params,
    );
    let _ = send_frame(state, serde_json::to_string(&request).unwrap_or_default()).await;
}

/// 新成员订阅（发完即忘）：名册只能推全量，订阅按去重集合增量发。
/// 独立 spawn 是为了不阻塞读循环——写锁在发送内等待
fn spawn_agent_subscription(state: &Arc<ConnState>, session_id: &str, agent_id: &str) {
    spawn_subscription(
        state,
        wem_protocol::wire::rpc::methods::AGENT_SUBSCRIBE,
        session_id,
        agent_id,
    );
}

/// 名册里消失的成员退订（发完即忘）：没人退，它在 daemon 侧的转发会挂到连接关闭
fn spawn_agent_unsubscription(state: &Arc<ConnState>, session_id: &str, agent_id: &str) {
    spawn_subscription(
        state,
        wem_protocol::wire::rpc::methods::AGENT_UNSUBSCRIBE,
        session_id,
        agent_id,
    );
}

fn spawn_subscription(
    state: &Arc<ConnState>,
    method: &'static str,
    session_id: &str,
    agent_id: &str,
) {
    let state = state.clone();
    let params = json!({ "session_id": session_id, "agent_id": agent_id });
    tokio::spawn(async move {
        send_fire_and_forget(&state, method, params).await;
    });
}

/// 焦点离开一个会话：退掉它在这条连接上的全部转发，子 agent 的订阅集合与
/// 重订名单一并清空——它们记的都是那个会话的成员
fn release_focus(state: &Arc<ConnState>, session_id: &str) {
    let agents = std::mem::take(
        &mut *state
            .subscribed_agents
            .lock()
            .unwrap_or_else(|e| e.into_inner()),
    );
    state
        .roster_agents
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    release_session(state, session_id, agents.into_iter().collect());
}

/// 退掉一个会话在这条连接上的转发：它的子 agent 各一条，再是它自己的两路
///（元数据 + 主 agent 事件）。订阅归连接、不随视图释放，离开视图的一方要自己退。
/// 发完即忘，没连上就不发：旧连接上的订阅随连接销毁，重连只重订焦点会话
fn release_session(state: &Arc<ConnState>, session_id: &str, agents: Vec<String>) {
    let state = state.clone();
    let session_id = session_id.to_string();
    tokio::spawn(async move {
        for agent_id in &agents {
            send_fire_and_forget(
                &state,
                wem_protocol::wire::rpc::methods::AGENT_UNSUBSCRIBE,
                json!({ "session_id": session_id, "agent_id": agent_id }),
            )
            .await;
        }
        send_fire_and_forget(
            &state,
            wem_protocol::wire::rpc::methods::SESSION_UNSUBSCRIBE,
            json!({ "session_id": session_id }),
        )
        .await;
    });
}

/// keepalive：每 IDLE_WINDOW 发 ping（服务端协议层自动回 pong，读循环借此
/// 保持空闲窗口内有流量）。发送失败/超时只跳过本帧继续循环——断线时写半边
/// 已死属预期，重连后 supervise 换上新 write 即恢复；若在此退出，重连后的
/// 连接再无 ping，空闲判死逻辑会把健康连接反复踢进重连循环。
async fn keepalive(state: Arc<ConnState>) {
    let mut tick = tokio::time::interval(IDLE_WINDOW);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        let mut write = state.write.lock().await;
        if let Some(w) = write.as_mut() {
            let _ = tokio::time::timeout(SEND_TIMEOUT, w.send(WsMessage::Ping(Vec::new().into())))
                .await;
        }
    }
}

#[async_trait]
impl DaemonApi for AgentClient {
    // ─── 连接态 ─────────────────────────────────────────────

    fn connected(&self) -> bool {
        // 覆盖 trait 默认（内存替身恒 true）——WS 实现反映断线重连状态
        self.state.connected.load(Ordering::Relaxed)
    }

    fn set_focus(&self, session_id: &str) {
        let previous = self
            .state
            .focus
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .replace(session_id.to_string());
        if previous.as_deref() == Some(session_id) {
            return;
        }
        // 纪元与序号是上一个会话的：留着会让重连带着它去续传新会话，纪元对不上、白问一次
        *self.state.cursor.write().unwrap_or_else(|e| e.into_inner()) = None;
        if let Some(previous) = previous {
            release_focus(&self.state, &previous);
        }
    }

    fn clear_focus(&self) {
        *self.state.cursor.write().unwrap_or_else(|e| e.into_inner()) = None;
        let previous = self
            .state
            .focus
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(previous) = previous {
            release_focus(&self.state, &previous);
        }
    }

    fn subscribe_events(&self) -> broadcast::Receiver<AgentEvent> {
        // 读循环把主 agent 的 agent.event 通知写进这条通道；订阅与焦点解耦——
        // 焦点只决定读循环转不转发，接收端是启动时那一个
        self.state.events_tx.subscribe()
    }

    // ─── agent 业务 ──────────────────────────────────────────

    async fn create_session(&self, opts: Option<CreateSessionRequest>) -> Result<String, String> {
        // 直接序列化协议类型：手拼 JSON 只映射 5 个字段，global/thinking
        // 会被静默丢弃（daemon 整包 decode，不报错但悄悄变成普通会话）
        let params = match opts {
            Some(o) => serde_json::to_value(&o).map_err(|e| e.to_string())?,
            // 空对象而不是 null：daemon 侧 decode 的是结构体，null 解不出来
            //（字段级 serde(default) 只认「字段缺省」，不认整个参数是 null）
            None => serde_json::json!({}),
        };
        // 建会话属生命周期组（sessions.*）：写成 session.create 会被 daemon
        // 判「未知 method」，而调用方 unwrap_or_default 把它变成空会话 id——
        // 一整轮都在对着空 id 报「未找到: session」。方法名的唯一来源见
        // wem_protocol::wire::rpc::methods
        let v = self
            .rpc::<Value>(wem_protocol::wire::rpc::methods::SESSIONS_CREATE, params)
            .await?;
        Ok(v.get("session_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string())
    }

    async fn start_chat(
        &self,
        session_id: &str,
        request: crate::daemon_api::StartChatRequest,
    ) -> Result<(), String> {
        self.set_focus(session_id);
        self.rpc::<Value>(
            wem_protocol::wire::rpc::methods::SESSION_SEND,
            json!({
                "session_id": session_id,
                "message": request.message,
                "request_id": request.request_id,
                "delivery": request.delivery,
                "attachments": request.attachments,
            }),
        )
        .await
        .map(|_| ())
    }

    async fn send_to_sub_agent(
        &self,
        session_id: &str,
        agent_id: &str,
        message: &str,
    ) -> Result<(), String> {
        self.rpc::<Value>(
            wem_protocol::wire::rpc::methods::SESSION_SEND_TO_SUB_AGENT,
            json!({ "session_id": session_id, "agent_id": agent_id, "message": message }),
        )
        .await
        .map(|_| ())
    }

    async fn resolve_permission(
        &self,
        session_id: &str,
        approval_id: &str,
        decision: &ApprovalDecision,
    ) -> Result<(), String> {
        self.rpc::<Value>(
            wem_protocol::wire::rpc::methods::SESSION_RESOLVE_PERMISSION,
            json!({
                "session_id": session_id,
                "approval_id": approval_id,
                "decision": decision,
            }),
        )
        .await
        .map(|_| ())
    }

    async fn resolve_question(
        &self,
        session_id: &str,
        reply: wem_protocol::wire::agent::event::QuestionReply,
    ) -> Result<(), String> {
        self.rpc::<Value>(
            wem_protocol::wire::rpc::methods::SESSION_RESOLVE_QUESTION,
            json!({ "session_id": session_id, "reply": reply }),
        )
        .await
        .map(|_| ())
    }

    async fn list_rewind_points(
        &self,
        session_id: &str,
    ) -> Result<Vec<wem_protocol::wire::agent::rewind::RewindPoint>, String> {
        let response = self
            .rpc::<RewindPointsResponse>(
                wem_protocol::wire::rpc::methods::SESSION_REWIND_POINTS,
                json!({ "session_id": session_id }),
            )
            .await?;
        Ok(response.points)
    }

    async fn rewind_conversation(
        &self,
        session_id: &str,
        point_id: &str,
        reason: &str,
    ) -> Result<(), String> {
        self.rpc::<Value>(
            wem_protocol::wire::rpc::methods::SESSION_REWIND_CONVERSATION,
            json!({
                "session_id": session_id,
                "point_id": point_id,
                "reason": reason,
            }),
        )
        .await
        .map(|_| ())
    }

    async fn search_history(&self, session_id: &str, query: &str) -> Result<Vec<String>, String> {
        let v = self
            .rpc::<Value>(
                wem_protocol::wire::rpc::methods::SESSION_SEARCH,
                json!({ "session_id": session_id, "query": query }),
            )
            .await?;
        Ok(v.get("hits")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn terminate_task(&self, session_id: &str, task_id: &str) -> Result<bool, String> {
        let v = self
            .rpc::<Value>(
                wem_protocol::wire::rpc::methods::SESSION_TASK_TERMINATE,
                json!({ "session_id": session_id, "task_id": task_id }),
            )
            .await?;
        Ok(v.get("stopped").and_then(Value::as_bool).unwrap_or(false))
    }

    async fn clear_session(&self, session_id: &str) -> Result<(), String> {
        self.rpc::<serde_json::Value>(
            wem_protocol::wire::rpc::methods::SESSION_CLEAR,
            serde_json::json!({ "session_id": session_id }),
        )
        .await?;
        Ok(())
    }

    async fn dequeue_input(&self, session_id: &str, id: &str) -> Result<String, String> {
        let v = self
            .rpc::<Value>(
                wem_protocol::wire::rpc::methods::SESSION_DEQUEUE,
                json!({ "session_id": session_id, "id": id }),
            )
            .await?;
        Ok(v.get("text")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string())
    }

    async fn task_output(
        &self,
        session_id: &str,
        task_id: &str,
        offset: Option<usize>,
    ) -> Result<TaskOutputResult, String> {
        let v = self
            .rpc::<Value>(
                wem_protocol::wire::rpc::methods::SESSION_TASK_OUTPUT,
                json!({ "session_id": session_id, "task_id": task_id, "offset": offset }),
            )
            .await?;
        serde_json::from_value(v).map_err(|e| e.to_string())
    }

    async fn abort_session(&self, session_id: &str) -> Result<(), String> {
        self.rpc::<Value>(
            wem_protocol::wire::rpc::methods::SESSION_ABORT,
            json!({ "session_id": session_id }),
        )
        .await
        .map(|_| ())
    }

    async fn destroy_session(&self, session_id: &str) -> Result<(), String> {
        self.rpc::<Value>(
            wem_protocol::wire::rpc::methods::SESSIONS_DESTROY,
            json!({ "session_id": session_id }),
        )
        .await
        .map(|_| ())
    }

    async fn list_models(&self) -> Result<Vec<String>, String> {
        let r = self
            .rpc::<Value>(
                wem_protocol::wire::rpc::methods::AGENT_MODEL_LIST,
                Value::Null,
            )
            .await?;
        r["models"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|m| m.as_str().map(String::from))
                    .collect()
            })
            .ok_or_else(|| format!("list_models 响应缺 models: {r}"))
    }

    async fn list_session_summaries(
        &self,
        folder: Option<&str>,
    ) -> Result<Vec<SessionSummary>, String> {
        let ws = folder.filter(|w| !w.is_empty());
        let r = self
            .rpc::<Value>(
                wem_protocol::wire::rpc::methods::SESSIONS_LIST,
                json!({ "folder": ws }),
            )
            .await?;
        serde_json::from_value(r["sessions"].clone()).map_err(|e| e.to_string())
    }

    async fn subscribe_session(
        &self,
        session_id: &str,
    ) -> Result<SessionSnapshot, SessionLoadError> {
        self.set_focus(session_id);
        let value = match call(
            &self.state,
            wem_protocol::wire::rpc::methods::SESSION_SUBSCRIBE,
            json!({ "session_id": session_id }),
        )
        .await
        {
            Ok(value) => value,
            Err(RpcFailure::Rpc { code, .. }) if code == wem_protocol::wire::jsonrpc::NOT_FOUND => {
                self.clear_focus();
                return Err(SessionLoadError::NotFound);
            }
            Err(RpcFailure::Rpc { message, .. }) => {
                return Err(SessionLoadError::Failed(message));
            }
            Err(RpcFailure::Protocol(message)) => {
                return Err(SessionLoadError::Failed(message));
            }
            Err(RpcFailure::Offline(message)) => {
                return Err(SessionLoadError::Offline(message));
            }
            Err(RpcFailure::Disconnected) => {
                return Err(SessionLoadError::Offline("连接已断开".to_string()));
            }
            Err(RpcFailure::Timeout { method, seconds }) => {
                return Err(SessionLoadError::Offline(format!(
                    "请求超时（{seconds}s）：{method}"
                )));
            }
        };
        let snapshot = serde_json::from_value::<SessionSnapshot>(value)
            .map_err(|error| SessionLoadError::Failed(error.to_string()))?;
        // 界面从这一份快照建起来，所以「看到第几条了」就是快照记的那一条
        *self.state.cursor.write().unwrap_or_else(|e| e.into_inner()) = Some((
            snapshot.main_agent.stream_epoch.clone(),
            snapshot.main_agent.last_seq,
        ));
        // 快照名册里已经在的成员现在就订上：观察它们的视图靠这条订阅收实时事件，
        // 不能等到下一次名册推送（成员状态不变就没有推送）
        sync_agent_subscriptions(&self.state, session_id, &snapshot.roster).await;
        Ok(snapshot)
    }

    async fn agent_history(
        &self,
        session_id: &str,
        agent_id: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<AgentHistoryPage, String> {
        let r = self
            .rpc::<Value>(
                wem_protocol::wire::rpc::methods::AGENT_HISTORY,
                json!({
                    "session_id": session_id,
                    "agent_id": agent_id,
                    "cursor": cursor,
                    "limit": limit,
                }),
            )
            .await?;
        serde_json::from_value(r).map_err(|e| e.to_string())
    }

    async fn context_snapshot(
        &self,
        session_id: &str,
        agent_id: &str,
    ) -> Result<wem_protocol::wire::agent::context::ContextSnapshot, String> {
        let r = self
            .rpc::<Value>(
                wem_protocol::wire::rpc::methods::AGENT_CONTEXT,
                json!({ "session_id": session_id, "agent_id": agent_id }),
            )
            .await?;
        serde_json::from_value(r).map_err(|e| e.to_string())
    }

    async fn update_context(
        &self,
        session_id: &str,
        context: &wem_protocol::wire::agent::context::UserContext,
    ) -> Result<(), String> {
        self.rpc::<Value>(
            wem_protocol::wire::rpc::methods::SESSION_UPDATE_CONTEXT,
            json!({ "session_id": session_id, "context": context }),
        )
        .await
        .map(|_| ())
    }

    async fn set_session_model(
        &self,
        session_id: &str,
        agent_id: Option<&str>,
        model: &str,
    ) -> Result<(), String> {
        // agent_id 省略即主 agent：不塞 null 而让字段整体缺席，payload 读起来
        // 与 daemon 侧「缺省 = 主 agent」的语义一致
        let mut payload = json!({ "session_id": session_id, "model": model });
        if let Some(agent_id) = agent_id {
            payload["agent_id"] = json!(agent_id);
        }
        self.rpc::<Value>(
            wem_protocol::wire::rpc::methods::SESSIONS_SET_MODEL,
            payload,
        )
        .await
        .map(|_| ())
    }

    async fn stats(&self) -> Result<StatsSnapshot, String> {
        self.rpc::<StatsSnapshot>(wem_protocol::wire::rpc::methods::AGENT_STATS, Value::Null)
            .await
    }

    async fn folder_info(
        &self,
        dir: &str,
    ) -> Result<wem_protocol::wire::folder_info::FolderInfo, String> {
        self.rpc::<wem_protocol::wire::folder_info::FolderInfo>(
            wem_protocol::wire::rpc::methods::FOLDER_INFO,
            serde_json::json!({ "dir": dir }),
        )
        .await
    }

    async fn server_version(&self) -> Result<String, String> {
        let r = self
            .rpc::<Value>(wem_protocol::wire::rpc::methods::SERVER_INFO, Value::Null)
            .await?;
        r["version"]
            .as_str()
            .map(String::from)
            .ok_or_else(|| format!("server.info 响应缺 version: {r}"))
    }

    async fn read_agent_settings(&self) -> Result<serde_json::Value, String> {
        let r = self
            .rpc::<Value>(
                wem_protocol::wire::rpc::methods::AGENT_CONFIG_READ,
                Value::Null,
            )
            .await?;
        Ok(r["agent"].clone())
    }

    async fn write_agent_settings(&self, agent: &serde_json::Value) -> Result<(), String> {
        self.rpc::<Value>(
            wem_protocol::wire::rpc::methods::AGENT_CONFIG_WRITE,
            json!({ "agent": agent }),
        )
        .await
        .map(|_| ())
    }

    async fn list_provider_models(
        &self,
        provider: &serde_json::Value,
    ) -> Result<Vec<String>, String> {
        #[derive(serde::Deserialize)]
        struct R {
            models: Vec<String>,
        }
        let r: R = self
            .rpc::<R>(
                wem_protocol::wire::rpc::methods::AGENT_PROVIDER_MODELS,
                json!({ "provider": provider }),
            )
            .await?;
        Ok(r.models)
    }

    async fn mcp_failures(&self) -> Result<std::collections::HashMap<String, String>, String> {
        #[derive(serde::Deserialize)]
        struct R {
            #[serde(default)]
            failures: std::collections::HashMap<String, String>,
        }
        let r: R = self
            .rpc::<R>(
                wem_protocol::wire::rpc::methods::AGENT_MCP_STATUS,
                Value::Null,
            )
            .await?;
        Ok(r.failures)
    }

    async fn list_permissions(
        &self,
        session_id: &str,
    ) -> Result<wem_protocol::wire::agent::permission::PermissionSnapshot, String> {
        // RPC 直接回 PermissionSnapshot（bypass + rules 一份快照）
        self.rpc(
            wem_protocol::wire::rpc::methods::SESSION_PERMISSIONS,
            serde_json::json!({ "session_id": session_id }),
        )
        .await
    }

    async fn compact(&self, session_id: &str) -> Result<(), String> {
        self.rpc::<serde_json::Value>(
            wem_protocol::wire::rpc::methods::SESSION_COMPACT,
            serde_json::json!({ "session_id": session_id }),
        )
        .await
        .map(|_| ())
    }

    // ─── 子 agent 观察 ──────────────────────────────────────

    async fn cancel_agent(&self, session_id: &str, agent_id: &str) -> Result<(), String> {
        self.rpc::<Value>(
            wem_protocol::wire::rpc::methods::AGENT_CANCEL,
            json!({ "session_id": session_id, "agent_id": agent_id }),
        )
        .await
        .map(|_| ())
    }

    fn subscribe_sub_events(&self) -> broadcast::Receiver<(String, AgentEvent)> {
        self.state.sub_events_tx.subscribe()
    }

    fn subscribe_roster(&self) -> broadcast::Receiver<(String, SessionRoster)> {
        self.state.roster_tx.subscribe()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wem_protocol::wire::rpc::notifications;

    /// 一条没有 socket 的连接，焦点在 session_id 上
    fn state_focused_on(session_id: &str) -> Arc<ConnState> {
        let state = ConnState::new(String::new(), None);
        *state.focus.write().unwrap_or_else(|e| e.into_inner()) = Some(session_id.to_string());
        state
    }

    /// 主 agent 的一条文本事件（线上形状）
    fn main_text_event(session_id: &str, agent_id: &str, text: &str) -> Value {
        serde_json::to_value(AgentStreamEvent {
            session_id: session_id.into(),
            agent_id: agent_id.into(),
            epoch: "e1".into(),
            seq: 1,
            event: AgentEvent::TextDelta { text: text.into() },
        })
        .expect("事件可序列化")
    }

    /// 两个会话都订着时，只有焦点会话的事件进视图：先按 session_id 认会话，再按
    /// agent_id 分主从。只按 agent_id 分，另一个会话的主 agent 事件会并进当前视图
    #[tokio::test]
    async fn only_the_focused_sessions_events_reach_the_view() {
        let state = state_focused_on("s1");
        let mut events = state.events_tx.subscribe();
        let mut sub_events = state.sub_events_tx.subscribe();

        dispatch_notification(
            &state,
            notifications::AGENT_EVENT,
            main_text_event(
                "s2",
                wem_protocol::wire::agent::kind::MAIN_AGENT_ID,
                "别的会话",
            ),
        )
        .await;
        assert!(
            events.try_recv().is_err(),
            "别的会话的主 agent 事件不进当前视图"
        );
        assert!(
            state
                .cursor
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .is_none(),
            "水位也只记焦点会话的"
        );
        dispatch_notification(
            &state,
            notifications::AGENT_EVENT,
            main_text_event("s2", "a1", "别的会话的子 agent"),
        )
        .await;
        assert!(
            sub_events.try_recv().is_err(),
            "别的会话的子 agent 事件不进观察流"
        );

        dispatch_notification(
            &state,
            notifications::AGENT_EVENT,
            main_text_event(
                "s1",
                wem_protocol::wire::agent::kind::MAIN_AGENT_ID,
                "当前会话",
            ),
        )
        .await;
        assert!(
            matches!(
                events.try_recv(),
                Ok(AgentEvent::TextDelta { text }) if text == "当前会话"
            ),
            "焦点会话的主 agent 事件进当前视图"
        );
        assert_eq!(
            *state.cursor.read().unwrap_or_else(|e| e.into_inner()),
            Some(("e1".to_string(), 1))
        );
        dispatch_notification(
            &state,
            notifications::AGENT_EVENT,
            main_text_event("s1", "a1", "当前会话的子 agent"),
        )
        .await;
        assert!(
            matches!(
                sub_events.try_recv(),
                Ok((agent_id, AgentEvent::TextDelta { text })) if agent_id == "a1" && text == "当前会话的子 agent"
            ),
            "焦点会话的子 agent 事件进观察流"
        );

        dispatch_notification(
            &state,
            notifications::AGENT_ERROR,
            json!({ "session_id": "s2", "error": "别处出错" }),
        )
        .await;
        assert!(events.try_recv().is_err(), "别的会话的错误不进当前视图");
        dispatch_notification(
            &state,
            notifications::AGENT_ERROR,
            json!({ "session_id": "s1", "error": "这里出错" }),
        )
        .await;
        assert!(
            matches!(
                events.try_recv(),
                Ok(AgentEvent::Error { message }) if message == "这里出错"
            ),
            "焦点会话的错误进当前视图"
        );
    }

    /// 名册里带一个子 agent a1
    fn roster_with_sub(agent_id: &str) -> SessionRoster {
        let entry = |id: &str, status: &str| wem_protocol::wire::agent::session::RosterEntry {
            id: id.into(),
            agent_id: Some(id.into()),
            name: String::new(),
            summary: String::new(),
            status: status.into(),
            model: "test".into(),
            running_tasks: 0,
        };
        SessionRoster {
            main_agent: entry("main", "idle"),
            sub_agents: vec![entry(agent_id, "running")],
            tasks: Vec::new(),
        }
    }

    /// 观察子 agent 靠对它的订阅收实时事件：名册里出现就订上，它的 TextDelta 进
    /// 观察流；切到别的会话后订阅退掉、事件不再进来。边界是会话 id 相同，
    /// 不是「焦点在主 agent」
    #[tokio::test]
    async fn sub_agent_events_reach_the_observe_stream_only_while_focused() {
        let state = state_focused_on("s1");
        let mut sub_events = state.sub_events_tx.subscribe();
        sync_agent_subscriptions(&state, "s1", &roster_with_sub("a1")).await;
        assert!(
            state
                .subscribed_agents
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains("a1"),
            "名册里的子 agent 要订上，观察视图才有实时事件"
        );

        dispatch_notification(
            &state,
            notifications::AGENT_EVENT,
            main_text_event("s1", "a1", "子 agent 的话"),
        )
        .await;
        assert!(
            matches!(
                sub_events.try_recv(),
                Ok((agent_id, AgentEvent::TextDelta { text })) if agent_id == "a1" && text == "子 agent 的话"
            ),
            "焦点会话里子 agent 的事件要进观察流"
        );

        let client = AgentClient {
            state: state.clone(),
        };
        client.set_focus("s2");
        assert!(
            state
                .subscribed_agents
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty(),
            "切走就退订上一个会话的成员"
        );
        dispatch_notification(
            &state,
            notifications::AGENT_EVENT,
            main_text_event("s1", "a1", "切走之后"),
        )
        .await;
        assert!(
            sub_events.try_recv().is_err(),
            "切走后不再收上一个会话的事件"
        );
    }

    /// 切走就退订上一个：焦点换人，上一个会话的子 agent 订阅集合与重订名单一并清空，
    /// 水位也不留给新会话。同一个会话再设焦点（断线恢复 / 滞后重取）不算切走
    #[tokio::test]
    async fn switching_focus_releases_the_previous_session() {
        let state = state_focused_on("s1");
        state
            .subscribed_agents
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert("a1".into());
        *state
            .roster_agents
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = vec!["a1".into()];
        *state.cursor.write().unwrap_or_else(|e| e.into_inner()) = Some(("e1".into(), 7));
        let client = AgentClient {
            state: state.clone(),
        };

        client.set_focus("s2");
        assert_eq!(
            *state.focus.read().unwrap_or_else(|e| e.into_inner()),
            Some("s2".to_string())
        );
        assert!(
            state
                .subscribed_agents
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
        );
        assert!(
            state
                .roster_agents
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
        );
        assert!(
            state
                .cursor
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .is_none()
        );

        state
            .subscribed_agents
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert("a1".into());
        client.set_focus("s2");
        assert_eq!(
            state
                .subscribed_agents
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .len(),
            1,
            "同会话重设焦点不动订阅集合"
        );

        client.clear_focus();
        assert!(
            state
                .subscribed_agents
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty(),
            "回到启动页：焦点会话的订阅一并退掉"
        );
    }
}
