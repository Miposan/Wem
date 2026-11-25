//! 事件转发：订阅建立后，把流推给客户端。
//!
//! 实时流不可回放，落后时不能静默跳过，显式通知客户端重新同步。
//! push_chat 是 session.send 的启动端，启动失败也走 agent.error 通知。

use std::sync::Arc;

use serde_json::json;
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use wem_agent::agent::SessionManager;
use wem_protocol::agent::event::AgentStreamEvent;

use super::connection::WsSink;
use super::respond::{SendOutcome, notify};

/// 订阅建立时刻的快照水位：epoch 相同且 seq 不超过水位的事件已经体现在快照里。
/// 订阅先于快照建立（快照不能丢窗口内的事件），转发时靠这个水位把「快照已包含」
/// 的那部分丢掉——顺序反过来是「先丢一段再补」，这里是「先接住再按水位去重」。
#[derive(Clone)]
pub(super) struct SnapshotWatermark {
    epoch: String,
    seq: u64,
}

impl SnapshotWatermark {
    pub(super) fn new(epoch: String, seq: u64) -> Self {
        Self { epoch, seq }
    }

    fn covers(&self, event: &AgentStreamEvent) -> bool {
        event.epoch == self.epoch && event.seq <= self.seq
    }
}

/// 单个 Agent 订阅的转发任务。
pub(super) async fn forward_agent_events(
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

pub(super) async fn forward_session_metadata(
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
    use super::{SnapshotWatermark, forward_agent_events, push_metadata};
    use tokio::sync::{broadcast, mpsc};
    use tokio_util::sync::CancellationToken;
    use wem_agent::agent::SessionManager;
    use wem_protocol::agent::event::{AgentEvent, AgentStreamEvent};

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
