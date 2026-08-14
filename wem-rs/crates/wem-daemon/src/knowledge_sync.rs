//! Knowledge 同步网关 — Loro CRDT 实时同步
//!
//! ⚠ **当前无前端消费者**：架构改为"后端权威 + 前端薄客户端"后，前端通过
//! ws.rs JSON-RPC（documents.*/blocks.*）操作 knowledge，不走 Loro 副本同步。
//! 此模块的 snapshot/sync 端点保留给**未来多 daemon CRDT 互同步**（桌面/移动/云
//! 各一个 daemon 时，daemon 间用 Loro snapshot/sync 互相同步）。当前单 daemon 下
//! 这些端点无消费者。
//!
//! 新架构下 knowledge 的**唯一暴露层**（取代老 REST CRUD）：
//! - `GET /api/v1/knowledge/snapshot/{doc_id}`：冷启动拉全量快照（二进制）
//! - `WS  /api/v1/knowledge/sync?doc={doc_id}`：双向收发 Loro update（二进制）
//!
//! 客户端持 LoroDoc 副本：启动 GET snapshot import 建立基线，之后 WS 增量同步。
//! daemon 是中转 + 持久化权威（agent 已分离，server 端不产生编辑，update 只在
//! 客户端间中转）。doc_id = `"index"` 同步文档树索引；否则同步该文档内容树。

use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::response::IntoResponse;
use dashmap::DashMap;
use futures::sink::SinkExt;
use futures::stream::StreamExt;
use serde::Deserialize;
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio::sync::Mutex;

use wem_core::error::AppError;
use wem_core::knowledge::storage::LoroBackend;

/// 同步网关共享状态：LoroBackend + per-doc 订阅者（update 广播）。
#[derive(Clone)]
pub struct KnowledgeSyncState {
    pub backend: Arc<LoroBackend>,
    /// doc_id → 订阅该 doc update 的客户端发送端列表
    subs: Arc<DashMap<String, Vec<UnboundedSender<Vec<u8>>>>>,
}

impl KnowledgeSyncState {
    pub fn new(backend: Arc<LoroBackend>) -> Self {
        Self {
            backend,
            subs: Arc::new(DashMap::new()),
        }
    }
}

/// GET /api/v1/knowledge/snapshot/{doc_id}
///
/// 返回 doc 的全量快照（二进制，`application/octet-stream`）。
/// 客户端冷启动 import 建立基线，之后走 WS sync 增量。
pub async fn snapshot(
    Path(doc_id): Path<String>,
    State(st): State<KnowledgeSyncState>,
) -> Result<Vec<u8>, AppError> {
    Ok(st.backend.export_snapshot(&doc_id)?)
}

/// WS /api/v1/knowledge/sync?doc={doc_id}
///
/// 双向二进制 Loro update 同步。客户端连上后：
/// - 发 `Binary(update bytes)` → server import 到该 doc + 广播给其他订阅者
/// - 收 `Binary(update bytes)` → 其他客户端的编辑（client import 到本地副本）
pub async fn sync(
    ws: WebSocketUpgrade,
    Query(q): Query<SyncDoc>,
    State(st): State<KnowledgeSyncState>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| run_sync(socket, q.doc, st))
}

#[derive(Deserialize)]
pub struct SyncDoc {
    pub doc: String,
}

async fn run_sync(socket: WebSocket, doc_id: String, st: KnowledgeSyncState) {
    let (sink, mut stream) = socket.split();
    let sink = Arc::new(Mutex::new(sink));

    // 订阅该 doc 的 update
    let (tx, mut rx) = unbounded_channel::<Vec<u8>>();
    st.subs.entry(doc_id.clone()).or_default().push(tx);

    // server → client：rx 收 update → 推 binary
    let sink_c = sink.clone();
    let push = tokio::spawn(async move {
        while let Some(bytes) = rx.recv().await {
            if sink_c.lock().await.send(Message::Binary(bytes.into())).await.is_err() {
                break;
            }
        }
    });

    // client → server：收 binary → import + 广播
    while let Some(msg) = stream.next().await {
        match msg {
            Ok(Message::Binary(bytes)) => {
                let update = bytes.to_vec();
                if let Err(e) = st.backend.import_update(&doc_id, &update) {
                    tracing::warn!("knowledge sync import[{doc_id}] failed: {e}");
                    continue;
                }
                // 广播给该 doc 所有订阅者（含发送方，Loro 按 frontiers 幂等去重）
                if let Some(list) = st.subs.get(&doc_id) {
                    for s in list.iter() {
                        let _ = s.send(update.clone());
                    }
                }
            }
            Ok(Message::Close(_)) | Err(_) => break,
            _ => continue,
        }
    }

    // 清理：移除已断开的订阅者，空列表则删除该 doc 的订阅条目
    if let Some(mut list) = st.subs.get_mut(&doc_id) {
        list.retain(|s| !s.is_closed());
        if list.is_empty() {
            drop(list);
            st.subs.remove(&doc_id);
        }
    }
    push.abort();
}
