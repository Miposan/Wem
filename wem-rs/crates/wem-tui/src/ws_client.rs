//! AgentClient — CLI 连 daemon 的 WebSocket JSON-RPC 客户端
//!
//! CLI（wem-tui）走这里连 daemon 的 /ws，不再进程内直连 wem-core。
//! 与桌面端（wem-web 的 ws.ts）走同一条协议，共享同一个 daemon 的运行态。
//!
//! 结构：
//! - 通用 AgentClient::rpc：发 JSON-RPC 请求，按 id 匹配响应
//! - AgentClient::subscribe_events：订阅 agent.event notification（转成 broadcast）
//! - 业务方法：agent（session/chat/model/stats）+ knowledge（documents/blocks）
//!
//! 事件流：后端 agent.chat 立即返回 ok，随后每个 AgentEvent 通过 agent.event
//! notification 推送，这里转成 broadcast::Sender<AgentEvent>，App 的 agent_rx 逻辑复用。

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::{broadcast, oneshot, Mutex};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use super::daemon_api::DaemonApi;
use wem_protocol::permission::ApprovalDecision;
use wem_protocol::message::Message;
use wem_protocol::event::AgentEvent;
use wem_protocol::chat_room::{CreateChatRoomRequest, ChatRoomSummary};
use wem_protocol::stats::StatsSnapshot;
use wem_protocol::knowledge::{Block, Document};

/// 写端类型（split 出的 sink 半边，Mutex 共享给并发 rpc）。
type WsWrite = futures_util::stream::SplitSink<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    WsMessage,
>;

/// daemon 的 JSON-RPC 客户端（连 /ws）
/// rpc 响应通道（后台读 task resolve pending 时用）
type PendingRpc = oneshot::Sender<Result<Value, String>>;

pub struct AgentClient {
    write: Arc<Mutex<WsWrite>>,
    /// rpc 进行中：id → oneshot（后台读 task 收到响应时 resolve）
    pending: Arc<Mutex<HashMap<u64, PendingRpc>>>,
    next_id: AtomicU64,
    /// agent.event notification → broadcast（App 的 agent_rx 数据源）
    events_tx: broadcast::Sender<AgentEvent>,
}

impl AgentClient {
    /// 连 daemon 的 /ws，启动后台读 task。
    pub async fn connect(url: &str) -> Result<Self, String> {
        let (ws, _) = connect_async(url).await.map_err(|e| e.to_string())?;
        let (write, mut read) = ws.split();

        let pending: Arc<Mutex<HashMap<u64, PendingRpc>>> = Arc::new(Mutex::new(HashMap::new()));
        let (events_tx, _) = broadcast::channel::<AgentEvent>(256);

        // 后台读：response（有 id 无 method）→ 匹配 pending；notification（有 method）→ 转事件
        let pending_clone = Arc::clone(&pending);
        let events_tx_clone = events_tx.clone();
        tokio::spawn(async move {
            while let Some(msg) = read.next().await {
                let text = match msg {
                    Ok(WsMessage::Text(t)) => t,
                    Ok(WsMessage::Close(_)) | Err(_) => break,
                    _ => continue,
                };
                let v: Value = match serde_json::from_str(&text) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                // 响应：有 id 且无 method
                if let Some(id) = v.get("id").and_then(|i| i.as_u64()) {
                    if v.get("method").is_none()
                        && let Some(tx) = pending_clone.lock().await.remove(&id) {
                            if let Some(err) = v.get("error").and_then(|e| e.get("message")).and_then(|m| m.as_str()) {
                                let _ = tx.send(Err(err.to_string()));
                            } else {
                                let _ = tx.send(Ok(v.get("result").cloned().unwrap_or(Value::Null)));
                            }
                        }
                }
                // notification：有 method
                else if v.get("method").and_then(|m| m.as_str()) == Some("agent.event")
                    && let Some(params) = v.get("params")
                        && let Ok(ev) = serde_json::from_value::<AgentEvent>(params.clone()) {
                            let _ = events_tx_clone.send(ev);
                        }
            }
        });

        Ok(Self {
            write: Arc::new(Mutex::new(write)),
            pending,
            next_id: AtomicU64::new(1),
            events_tx,
        })
    }

    /// 发 JSON-RPC 请求，返回反序列化后的结果。
    async fn rpc<T: DeserializeOwned>(&self, method: &str, params: Value) -> Result<T, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        let req = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        self.write
            .lock()
            .await
            .send(WsMessage::Text(req.to_string().into()))
            .await
            .map_err(|e| e.to_string())?;

        match rx.await {
            Ok(Ok(v)) => serde_json::from_value(v).map_err(|e| e.to_string()),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("rpc 通道关闭".to_string()),
        }
    }

    /// 订阅 agent 事件流（broadcast::Receiver，App 的 agent_rx 用）。
    pub fn subscribe_events(&self) -> broadcast::Receiver<AgentEvent> {
        self.events_tx.subscribe()
    }

}

#[async_trait]
impl DaemonApi for AgentClient {
    // ─── agent 业务 ──────────────────────────────────────────

    async fn create_chat_room(&self, opts: Option<CreateChatRoomRequest>) -> Result<String, String> {
        let params = opts.map(|o| {
            json!({
                "model": o.model,
                "temperature": o.temperature,
                "max_context_tokens": o.max_context_tokens,
                "system_prompt": o.system_prompt,
                "working_dir": o.working_dir,
                "allowed_tools": o.allowed_tools,
            })
        });
        let r = self
            .rpc::<Value>("chat_rooms.create", params.unwrap_or(Value::Null))
            .await?;
        r["chat_room_id"]
            .as_str()
            .map(String::from)
            .ok_or_else(|| format!("create_chat_room 响应缺 chat_room_id: {r}"))
    }

    /// 发消息并订阅流式事件。先订阅再 rpc（避免漏事件）。
    async fn start_chat(
        &self,
        chat_room_id: &str,
        message: &str,
        request_id: &str,
    ) -> Result<broadcast::Receiver<AgentEvent>, String> {
        let rx = self.subscribe_events();
        self.rpc::<Value>(
            "chat_room.send",
            json!({ "chat_room_id": chat_room_id, "message": message, "request_id": request_id }),
        )
        .await?;
        Ok(rx)
    }

    async fn resolve_permission(
        &self,
        chat_room_id: &str,
        decision: &ApprovalDecision,
    ) -> Result<(), String> {
        self.rpc::<Value>(
            "chat_room.resolve_permission",
            json!({ "chat_room_id": chat_room_id, "decision": decision }),
        )
        .await
        .map(|_| ())
    }

    async fn abort_chat_room(&self, chat_room_id: &str) -> Result<(), String> {
        self.rpc::<Value>("chat_room.abort", json!({ "chat_room_id": chat_room_id }))
            .await
            .map(|_| ())
    }

    async fn list_models(&self) -> Result<Vec<String>, String> {
        let r = self.rpc::<Value>("agent.model.list", Value::Null).await?;
        r["models"]
            .as_array()
            .map(|a| a.iter().filter_map(|m| m.as_str().map(String::from)).collect())
            .ok_or_else(|| format!("list_models 响应缺 models: {r}"))
    }

    async fn list_chat_room_summaries(&self) -> Result<Vec<ChatRoomSummary>, String> {
        let r = self.rpc::<Value>("chat_rooms.list", Value::Null).await?;
        serde_json::from_value(r["chat_rooms"].clone()).map_err(|e| e.to_string())
    }

    /// 取 session 历史（供 /resume 重建消息）。
    async fn get_chat_room(&self, chat_room_id: &str) -> Result<Vec<Message>, String> {
        let r = self
            .rpc::<Value>("chat_rooms.get", json!({ "chat_room_id": chat_room_id }))
            .await?;
        serde_json::from_value(r["messages"].clone()).map_err(|e| e.to_string())
    }

    async fn update_context(
        &self,
        chat_room_id: &str,
        context: &wem_protocol::chat_room::UserContext,
    ) -> Result<(), String> {
        self.rpc::<Value>(
            "chat_room.update_context",
            json!({ "chat_room_id": chat_room_id, "context": context }),
        )
        .await
        .map(|_| ())
    }

    async fn set_chat_room_model(&self, chat_room_id: &str, model: &str) -> Result<(), String> {
        self.rpc::<Value>(
            "chat_rooms.set_model",
            json!({ "chat_room_id": chat_room_id, "model": model }),
        )
        .await
        .map(|_| ())
    }

    async fn stats(&self) -> Result<StatsSnapshot, String> {
        self.rpc::<StatsSnapshot>("agent.stats", Value::Null).await
    }

    async fn list_permissions(
        &self,
        chat_room_id: &str,
    ) -> Result<Vec<wem_protocol::permission::PermissionRule>, String> {
        #[derive(serde::Deserialize)]
        struct R { rules: Vec<wem_protocol::permission::PermissionRule> }
        let r: R = self
            .rpc::<R>("chat_room.permissions", serde_json::json!({ "chat_room_id": chat_room_id }))
            .await?;
        Ok(r.rules)
    }

    async fn compact(&self, chat_room_id: &str) -> Result<(), String> {
        self.rpc::<serde_json::Value>(
            "chat_room.compact",
            serde_json::json!({ "chat_room_id": chat_room_id }),
        )
        .await
        .map(|_| ())
    }

    // ─── knowledge 业务（docs 视图）──────────────────────────

    async fn list_documents(&self) -> Result<Vec<Document>, String> {
        let r = self.rpc::<Value>("documents.list", Value::Null).await?;
        serde_json::from_value(r["documents"].clone()).map_err(|e| e.to_string())
    }

    async fn list_blocks(&self, doc_id: &str) -> Result<Vec<Block>, String> {
        let r = self
            .rpc::<Value>("blocks.list", json!({ "doc_id": doc_id }))
            .await?;
        serde_json::from_value(r["blocks"].clone()).map_err(|e| e.to_string())
    }

    async fn create_document(&self, doc: &Document) -> Result<(), String> {
        self.rpc::<Value>("documents.create", serde_json::to_value(doc).map_err(|e| e.to_string())?)
            .await
            .map(|_| ())
    }

    async fn delete_document(&self, doc_id: &str) -> Result<(), String> {
        self.rpc::<Value>("documents.delete", json!({ "id": doc_id }))
            .await
            .map(|_| ())
    }

    async fn replace_doc_blocks(&self, doc_id: &str, blocks: &[Block]) -> Result<(), String> {
        self.rpc::<Value>(
            "blocks.replace_all",
            json!({ "doc_id": doc_id, "blocks": blocks }),
        )
        .await
        .map(|_| ())
    }
}
