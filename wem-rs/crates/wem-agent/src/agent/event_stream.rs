//! 单个 Agent 的实时事件流。
//!
//! 事件只在显式订阅者之间分发；每条更新携带流 epoch 和单调序号。对话事实
//! 仍由 AgentMessageLog 持久化，实时流只负责在线过程。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::broadcast;

use crate::agent::events::AgentUpdate;

const EVENT_CAPACITY: usize = 256;

/// 给断线重连的订阅者补发时，最多往回记这么多条。隔得更久的补不齐，退回拿快照
const REPLAY_CAPACITY: usize = 512;

/// 一个成员的实时流上的一条更新：它属于谁、在哪个纪元里排第几，加上内核事件
/// 本身。序号只在同一 epoch 内单调——重装/重连后纪元换新，序号从头开始
#[derive(Debug, Clone)]
pub struct SequencedUpdate {
    pub session_id: String,
    pub agent_id: String,
    pub epoch: String,
    pub seq: u64,
    pub update: AgentUpdate,
}

#[derive(Clone)]
pub struct AgentEventStream {
    inner: Arc<Inner>,
}

struct Inner {
    session_id: String,
    agent_id: String,
    epoch: String,
    next_seq: AtomicU64,
    tx: broadcast::Sender<SequencedUpdate>,
    /// 最近发过的更新，序号连续。只给重连的订阅者补发用
    recent: Mutex<VecDeque<SequencedUpdate>>,
}

impl AgentEventStream {
    pub fn new(session_id: impl Into<String>, agent_id: impl Into<String>) -> Self {
        let (tx, _) = broadcast::channel(EVENT_CAPACITY);
        Self {
            inner: Arc::new(Inner {
                session_id: session_id.into(),
                agent_id: agent_id.into(),
                epoch: uuid::Uuid::new_v4().to_string(),
                next_seq: AtomicU64::new(0),
                tx,
                recent: Mutex::new(VecDeque::with_capacity(REPLAY_CAPACITY)),
            }),
        }
    }

    pub fn epoch(&self) -> &str {
        &self.inner.epoch
    }

    pub fn last_seq(&self) -> u64 {
        self.inner.next_seq.load(Ordering::Acquire)
    }

    /// 发送一条更新。没有订阅者属于正常情况，调用方继续执行。
    pub fn send(&self, update: AgentUpdate) -> bool {
        let seq = self.inner.next_seq.fetch_add(1, Ordering::AcqRel) + 1;
        let event = SequencedUpdate {
            session_id: self.inner.session_id.clone(),
            agent_id: self.inner.agent_id.clone(),
            epoch: self.inner.epoch.clone(),
            seq,
            update,
        };
        self.remember(&event);
        self.inner.tx.send(event).is_ok()
    }

    /// 记住最近发过的几条，给断线重连的订阅者补发。先记再发：补发的内容和实时流
    /// 都以这份记录的末尾为界，刚发出的这一条不会落在两边之间
    fn remember(&self, event: &SequencedUpdate) {
        let mut recent = self.inner.recent.lock().unwrap_or_else(|e| e.into_inner());
        recent.push_back(event.clone());
        if recent.len() > REPLAY_CAPACITY {
            recent.pop_front();
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<SequencedUpdate> {
        self.inner.tx.subscribe()
    }

    /// 给断线重连的订阅者补发：它报上「看到第 seq 条了」，这里交回 seq 之后、到现在
    /// 为止的全部更新。纪元对不上、它要的那一条已经被挤出去、或者它报的序号比最新的
    /// 还靠后，都交回 None，由调用方退回拿快照
    pub fn replay_since(&self, epoch: &str, seq: u64) -> Option<Vec<SequencedUpdate>> {
        if epoch != self.inner.epoch {
            return None;
        }
        let recent = self.inner.recent.lock().unwrap_or_else(|e| e.into_inner());
        let last = self.inner.next_seq.load(Ordering::Acquire);
        if seq > last {
            return None;
        }
        // recent 里是连续的最近几条，最早一条的序号 = 最新序号 − 条数 + 1
        let first_kept = last - recent.len() as u64 + 1;
        // 它要的下一条已经被挤出去，中间缺一段，补不了
        if seq + 1 < first_kept {
            return None;
        }
        Some(
            recent
                .iter()
                .filter(|event| event.seq > seq)
                .cloned()
                .collect(),
        )
    }
}

impl std::fmt::Debug for AgentEventStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentEventStream")
            .field("session_id", &self.inner.session_id)
            .field("agent_id", &self.inner.agent_id)
            .field("epoch", &self.inner.epoch)
            .field("last_seq", &self.last_seq())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::sessions::history::RunOutcome;

    #[tokio::test]
    async fn stream_is_isolated_and_sequenced() {
        let first = AgentEventStream::new("s1", "main");
        let second = AgentEventStream::new("s1", "sub-1");
        let mut first_rx = first.subscribe();
        let mut second_rx = second.subscribe();

        first.send(AgentUpdate::RunSettled {
            outcome: RunOutcome::Completed,
        });
        second.send(AgentUpdate::TextDelta { text: "sub".into() });

        let event = first_rx.recv().await.unwrap();
        assert_eq!(event.session_id, "s1");
        assert_eq!(event.agent_id, "main");
        assert_eq!(event.seq, 1);
        assert_eq!(first.last_seq(), 1);

        let event = second_rx.recv().await.unwrap();
        assert_eq!(event.agent_id, "sub-1");
        assert_eq!(event.seq, 1);
        assert_ne!(first.epoch(), second.epoch());
    }

    #[test]
    fn replay_continues_after_the_cursor_and_gives_up_when_too_far_back() {
        let stream = AgentEventStream::new("s1", "main");
        let settled = || AgentUpdate::RunSettled {
            outcome: RunOutcome::Completed,
        };
        for _ in 0..5 {
            stream.send(settled());
        }
        let epoch = stream.epoch().to_string();

        // 一条都没看过：从头发
        assert_eq!(stream.replay_since(&epoch, 0).unwrap().len(), 5);
        // 看到第 3 条：只补后两条
        let replayed = stream.replay_since(&epoch, 3).unwrap();
        assert_eq!(
            replayed.iter().map(|event| event.seq).collect::<Vec<_>>(),
            [4, 5]
        );
        // 已经是最新：没有可补的
        assert!(stream.replay_since(&epoch, 5).unwrap().is_empty());
        // 纪元变了：补不了
        assert!(stream.replay_since("another-epoch", 3).is_none());
        // 隔得太久：要的那一条已经被挤出去
        for _ in 0..REPLAY_CAPACITY {
            stream.send(settled());
        }
        assert!(stream.replay_since(&epoch, 3).is_none());
    }
}
