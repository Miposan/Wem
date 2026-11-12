//! 单个 Agent 的实时事件流。
//!
//! 事件只在显式订阅者之间分发；每个事件携带流 epoch 和单调序号。对话事实
//! 仍由 `AgentMessageLog` 持久化，实时流只负责在线过程。

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::broadcast;
use wem_protocol::event::AgentEvent;
use wem_protocol::session::AgentStreamEvent;

const EVENT_CAPACITY: usize = 256;

#[derive(Clone)]
pub struct AgentEventStream {
    inner: Arc<Inner>,
}

struct Inner {
    session_id: String,
    agent_id: String,
    epoch: String,
    next_seq: AtomicU64,
    tx: broadcast::Sender<AgentStreamEvent>,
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
            }),
        }
    }

    pub fn session_id(&self) -> &str {
        &self.inner.session_id
    }

    pub fn agent_id(&self) -> &str {
        &self.inner.agent_id
    }

    pub fn epoch(&self) -> &str {
        &self.inner.epoch
    }

    pub fn last_seq(&self) -> u64 {
        self.inner.next_seq.load(Ordering::Acquire)
    }

    /// 发送一条在线事件。没有订阅者属于正常情况，调用方继续执行。
    pub fn send(&self, event: AgentEvent) -> bool {
        let seq = self.inner.next_seq.fetch_add(1, Ordering::AcqRel) + 1;
        self.inner
            .tx
            .send(AgentStreamEvent {
                session_id: self.inner.session_id.clone(),
                agent_id: self.inner.agent_id.clone(),
                epoch: self.inner.epoch.clone(),
                seq,
                event,
            })
            .is_ok()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<AgentStreamEvent> {
        self.inner.tx.subscribe()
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
    use wem_protocol::event::AgentEvent;

    #[tokio::test]
    async fn stream_is_isolated_and_sequenced() {
        let first = AgentEventStream::new("s1", "main");
        let second = AgentEventStream::new("s1", "sub-1");
        let mut first_rx = first.subscribe();
        let mut second_rx = second.subscribe();

        first.send(AgentEvent::RunSettled);
        second.send(AgentEvent::TextDelta { text: "sub".into() });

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
}
