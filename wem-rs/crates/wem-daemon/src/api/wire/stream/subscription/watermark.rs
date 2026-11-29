//! 续传水位：客户端带上「我看到第几条了」时，从这里决定是补发还是退回快照。

use std::sync::Arc;

use serde_json::Value;

use wem_agent::agent::SessionRegistry;
use wem_agent::agent::event_stream::SequencedUpdate;

// ─── 水位 ───────────────────────────────────────────────────────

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

    pub(super) fn covers(&self, event: &SequencedUpdate) -> bool {
        event.epoch == self.epoch && event.seq <= self.seq
    }
}

// ─── 续传还是快照 ───────────────────────────────────────────────

/// 订阅时带上了「我看到第 seq 条了」：从事件流里把之后的事件取出来，交给转发任务
/// 先补发。取不到就不补，水位回到快照的那一条，客户端按快照重建。
/// 交回的是水位、要补发的事件、以及有没有续传上（续传上了记的是从第几条之后）
pub(super) async fn resume_or_snapshot(
    sessions: &Arc<SessionRegistry>,
    session_id: &str,
    agent_id: &str,
    since: Option<&Value>,
    snapshot_epoch: &str,
    snapshot_last_seq: u64,
) -> (SnapshotWatermark, Vec<SequencedUpdate>, Option<u64>) {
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

#[cfg(test)]
mod tests {
    use super::SnapshotWatermark;
    use wem_agent::agent::event_stream::SequencedUpdate;
    use wem_agent::agent::events::AgentUpdate;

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
}
