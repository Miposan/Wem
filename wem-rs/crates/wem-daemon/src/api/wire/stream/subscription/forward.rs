//! 转发任务：每会话一条的元数据推送、每 Agent 一条的事件推送，外加 session.send 的启动端。

use std::sync::Arc;

use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

use wem_agent::agent::SessionRegistry;
use wem_agent::agent::event_stream::SequencedUpdate;
use wem_protocol::wire::rpc::notifications;

use super::watermark::SnapshotWatermark;
use crate::api::wire::stream::projection::{agent_stream_event, notify_agent_error, push_metadata};
use crate::api::wire::stream::sink::{SendOutcome, WsSink, notify};

// ─── 事件转发 ───────────────────────────────────────────────────

/// 单个 Agent 订阅的转发任务。
pub(super) async fn forward_agent_events(
    mut events: broadcast::Receiver<SequencedUpdate>,
    watermark: SnapshotWatermark,
    replay: Vec<SequencedUpdate>,
    session_id: String,
    agent_id: String,
    sink: WsSink,
    closed: CancellationToken,
) {
    // 先把断线期间没看到的事件按序补上，再接实时流。两段之间不丢不重：订阅在取
    // 补发内容之前就建立了，重叠的那部分由水位挡掉
    for event in replay {
        if matches!(
            notify(
                &sink,
                notifications::AGENT_EVENT,
                &agent_stream_event(&event)
            )
            .await,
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
                        notify(&sink, notifications::AGENT_EVENT, &agent_stream_event(&event))
                            .await,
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
                    if matches!(
                        notify_agent_error(&sink, &session_id, message).await,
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

/// 单个会话元数据的转发任务。
pub(super) async fn forward_session_metadata(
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

// ─── 发起一轮 ───────────────────────────────────────────────────

/// session.send 的启动端：成功即返回（事件经每连接的转发任务推送）；
/// 启动失败（busy / 重复请求等）以 agent.error 通知回发起连接。
pub(crate) async fn push_chat(
    runtime: Arc<SessionRegistry>,
    session_id: &str,
    message: String,
    request_id: Option<String>,
    delivery: Option<wem_agent::agent::inbox::DeliveryTiming>,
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
        let _ = notify_agent_error(&sink, session_id, msg).await;
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{SnapshotWatermark, forward_agent_events, forward_session_metadata};
    use tokio::sync::{broadcast, mpsc};
    use tokio_util::sync::CancellationToken;
    use wem_agent::agent::event_stream::SequencedUpdate;
    use wem_agent::agent::events::AgentUpdate;
    use wem_protocol::wire::agent::event::AgentStreamEvent;

    fn stream_event(epoch: &str, seq: u64) -> SequencedUpdate {
        SequencedUpdate {
            session_id: "s".into(),
            agent_id: "main".into(),
            epoch: epoch.into(),
            seq,
            update: AgentUpdate::TextDelta {
                text: format!("t{seq}"),
            },
        }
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

    /// 订阅归连接，不随会话对象消亡：会话闲置卸载、再从库重建，转发任务手里
    /// 那条通道没断过——重建之后的事件接着送到客户端，纪元与序号都接得上
    #[tokio::test]
    async fn forward_keeps_delivering_across_session_unload_and_reload() {
        let sessions = hub_with_db();
        let id = sessions
            .create_session(wem_agent::agent::runtime::AgentConfig::default())
            .expect("建会话");
        let events = sessions
            .subscribe_agent_events(&id, "main")
            .await
            .expect("订阅主 agent");
        let stream = sessions.get_event_sender(&id).expect("事件流");
        let epoch = stream.epoch().to_string();
        let (sink, mut outbox) = mpsc::channel(8);
        let closed = CancellationToken::new();
        let task = tokio::spawn(forward_agent_events(
            events,
            SnapshotWatermark::new(epoch.clone(), stream.last_seq()),
            Vec::new(),
            id.clone(),
            "main".into(),
            sink,
            closed.clone(),
        ));

        assert!(sessions.unload_session(&id).await, "闲置卸载");
        assert!(sessions.load_session(&id).await, "按需重建");
        sessions
            .get_event_sender(&id)
            .expect("重建后的事件流")
            .send(AgentUpdate::TextDelta {
                text: "重建之后".into(),
            });

        let frame = tokio::time::timeout(std::time::Duration::from_secs(2), outbox.recv())
            .await
            .expect("重建之后的事件应经原来那条转发任务送达")
            .expect("通道开");
        assert_eq!(frame_seq(frame), 1, "序号从停泊时接着走");
        assert!(
            !task.is_finished(),
            "会话换出内存不是转发任务退出的理由：订阅还挂在连接上"
        );
        closed.cancel();
        let _ = task.await;
    }

    /// 名册的转发同理：会话回到内存时推一次全量，还挂着的订阅者据此对齐
    ///（卸载期间子 Agent 以休眠态恢复，状态与卸载前不同）
    #[tokio::test]
    async fn metadata_forward_pushes_the_fresh_roster_after_a_reload() {
        let sessions = hub_with_db();
        let id = sessions
            .create_session(wem_agent::agent::runtime::AgentConfig::default())
            .expect("建会话");
        let metadata = sessions
            .subscribe_session_metadata(&id)
            .await
            .expect("订阅元数据");
        let (sink, mut outbox) = mpsc::channel(8);
        let closed = CancellationToken::new();
        let task = tokio::spawn(forward_session_metadata(
            metadata,
            sessions.clone(),
            id.clone(),
            sink,
            closed.clone(),
        ));

        assert!(sessions.unload_session(&id).await, "闲置卸载");
        assert!(sessions.load_session(&id).await, "按需重建");

        let frame = tokio::time::timeout(std::time::Duration::from_secs(2), outbox.recv())
            .await
            .expect("会话回到内存应推一次全量名册")
            .expect("通道开");
        let axum::extract::ws::Message::Text(text) = frame else {
            panic!("应为文本帧");
        };
        let value: serde_json::Value = serde_json::from_str(text.as_str()).expect("JSON 帧");
        assert_eq!(
            value["method"],
            wem_protocol::wire::rpc::notifications::SESSION_METADATA
        );
        assert_eq!(value["params"]["session_id"], id.as_str());
        closed.cancel();
        let _ = task.await;
    }

    /// 一个带库的会话表：卸载之后要能从库重建，才谈得上订阅跨卸载
    fn hub_with_db() -> Arc<wem_agent::agent::SessionRegistry> {
        Arc::new(wem_agent::agent::SessionRegistry::with_db(
            wem_agent::repo::init_memory_db(),
            Default::default(),
            wem_provider::ModelRegistry::empty(),
            wem_agent::agent::tools::ToolRegistry::new(),
            wem_agent::agent::hooks::HookEngine::new(Vec::new()),
        ))
    }
}
