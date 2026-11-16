//! Store 变更广播 —— 知识库事件 → 全部 WS 连接的 notification
//!
//! store 是知识库单一真相来源：人经 RPC、agent 经 doc_* 工具、未来 Loro 远端
//! update 都会写入 store 并发出 StoreEvent。这里统一转发给前端，取代 RPC
//! handler 里零散的显式广播（单一广播来源，避免重复/遗漏）。

use std::sync::Arc;

use dashmap::DashMap;
use serde_json::json;

use wem_core::knowledge::storage::{SqliteStore, StoreEvent};

use super::handler::{WsSink, notify};

/// 订阅 store 变更并广播给所有活跃 WS 连接（daemon 启动时 spawn 一次）。
pub(crate) fn spawn_store_broadcaster(
    store: Arc<SqliteStore>,
    connections: Arc<DashMap<usize, WsSink>>,
) {
    tokio::spawn(async move {
        let mut rx = store.subscribe();
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    let (method, params) = store_event_to_notification(&ev);
                    broadcast(&connections, method, params).await;
                }
                // 落后是丢帧不是关闭：丢掉的那几帧已经过时（前端会重取数据），
                // 但循环必须活着——退出会让知识库推送在整个 daemon 生命周期里
                // 静默死亡
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, "store 广播落后，丢弃部分帧后继续");
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

/// StoreEvent → (notification method, params)。前端订阅这些 method（见 WemEditor / Sidebar）。
fn store_event_to_notification(ev: &StoreEvent) -> (&'static str, serde_json::Value) {
    match ev {
        StoreEvent::DocumentCreated { document } => (
            wem_protocol::rpc::notifications::DOCUMENT_CREATED,
            json!({ "document": document }),
        ),
        StoreEvent::DocumentUpdated { doc_id } => (
            wem_protocol::rpc::notifications::DOCUMENT_UPDATED,
            json!({ "doc_id": doc_id }),
        ),
        StoreEvent::DocumentDeleted { doc_id } => (
            wem_protocol::rpc::notifications::DOCUMENT_DELETED,
            json!({ "doc_id": doc_id }),
        ),
        StoreEvent::BlockCreated { block } => (
            wem_protocol::rpc::notifications::BLOCK_CREATED,
            json!({ "block": block }),
        ),
        StoreEvent::BlockUpdated { doc_id, block_id } => (
            wem_protocol::rpc::notifications::BLOCK_UPDATED,
            json!({ "doc_id": doc_id, "block_id": block_id }),
        ),
        StoreEvent::BlockDeleted { doc_id, block_id } => (
            wem_protocol::rpc::notifications::BLOCK_DELETED,
            json!({ "doc_id": doc_id, "block_id": block_id }),
        ),
    }
}

/// 广播 notification 给所有连接（先 collect sinks clone 释放读锁，再逐个 notify）。
async fn broadcast(connections: &DashMap<usize, WsSink>, method: &str, params: serde_json::Value) {
    let sinks: Vec<WsSink> = connections.iter().map(|e| e.value().clone()).collect();
    for sink in &sinks {
        let _ = notify(sink, method, &params).await;
    }
}
