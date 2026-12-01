//! SessionChannels — 会话对外的通道：主 Agent 与各子 Agent 的事件流、会话元数据
//!
//! 订阅归连接所有，通道的生命周期因此长于 Session 对象。驻留时通道由 Session 持有；
//! 卸载时停泊在会话表（SessionRegistry）名下，重建时原样认领——同一个纪元、序号
//! 接着走，订阅者看不出会话换出过内存。子 Agent 休眠时「流归成员身份」是同一条规则，
//! 这里只是把它抬到会话这一级。
//!
//! 会话在内存里的时候，事件流的唯一出处是成员表（主 Agent 的条目与子 Agent 各自的
//! 条目）；这里只在两个时刻出现：装配时交出通道，卸载时从成员表收拢一份停泊。

use std::collections::HashMap;

use tokio::sync::broadcast;

use crate::agent::event_stream::AgentEventStream;
use crate::agent::identity::MAIN_AGENT_ID;

/// 元数据通道的容量：一次名册、队列或工具面变化发一条信号，转发任务收到就重推全量，
/// 慢的订阅者落后了也是直接补发当前投影——这里只需要容得下一轮对话里的变化次数
const METADATA_CAPACITY: usize = 64;

#[derive(Clone)]
pub(crate) struct SessionChannels {
    /// 主 Agent 的事件流
    main: AgentEventStream,
    /// 会话元数据变化信号（载荷 session_id）
    metadata: broadcast::Sender<String>,
    /// 子 Agent 的事件流，按 agent id
    sub_agents: HashMap<String, AgentEventStream>,
}

impl SessionChannels {
    /// 新会话的通道：全新的纪元。主 Agent 的事件流由调用方建——它带着主 Agent
    /// 的账本入口，那不是通道自己的事
    pub(crate) fn fresh(main: AgentEventStream) -> Self {
        Self {
            main,
            metadata: broadcast::channel(METADATA_CAPACITY).0,
            sub_agents: HashMap::new(),
        }
    }

    /// 驻留会话的通道快照：卸载时从成员表收拢，停泊到会话表名下
    pub(crate) fn collected(
        main: AgentEventStream,
        metadata: broadcast::Sender<String>,
        sub_agents: HashMap<String, AgentEventStream>,
    ) -> Self {
        Self {
            main,
            metadata,
            sub_agents,
        }
    }

    pub(crate) fn main(&self) -> AgentEventStream {
        self.main.clone()
    }

    pub(crate) fn metadata(&self) -> broadcast::Sender<String> {
        self.metadata.clone()
    }

    /// 一个成员的事件流：停泊的子 Agent 流认领回来（同一个纪元接着用），
    /// 主 Agent 恒取主流，其余没有停泊的就用调用方给的新建。认领是幂等的——
    /// 停泊流已经被回收就当第一次建
    pub(crate) fn take_member_stream(
        &mut self,
        agent_id: &str,
        new_stream: impl FnOnce() -> AgentEventStream,
    ) -> AgentEventStream {
        if agent_id == MAIN_AGENT_ID {
            return self.main.clone();
        }
        self.sub_agents.remove(agent_id).unwrap_or_else(new_stream)
    }

    /// 还有订阅者在看吗：任何一条通道上挂着接收端就算
    pub(crate) fn has_subscribers(&self) -> bool {
        self.main.has_subscribers()
            || self.metadata.receiver_count() > 0
            || self
                .sub_agents
                .values()
                .any(AgentEventStream::has_subscribers)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// 认领是幂等的：停泊流在就沿用（同一个纪元），被回收了就新建，两条路都不报错
    #[test]
    fn taking_a_member_stream_reuses_the_parked_one_or_starts_a_new_epoch() {
        let mut parked = SessionChannels::fresh(AgentEventStream::new("s1", "main"));
        let worker = parked.take_member_stream("sub-1", || AgentEventStream::new("s1", "sub-1"));
        let worker_epoch = worker.epoch().to_string();
        // 停泊表里留下 sub-1 的流（模拟上一次卸载时收拢）
        let mut reloaded = SessionChannels::collected(
            parked.main(),
            parked.metadata(),
            HashMap::from([("sub-1".to_string(), worker)]),
        );

        let claimed = reloaded.take_member_stream("sub-1", || unreachable!("停泊流在：不该新建"));
        assert_eq!(claimed.epoch(), worker_epoch, "停泊流在：同一个纪元接着用");
        assert_eq!(claimed.last_seq(), 0);

        // 再取一次：上一次已经认领走了，这时当第一次建——新纪元，不是报错
        let fresh = reloaded.take_member_stream("sub-1", || AgentEventStream::new("s1", "sub-1"));
        assert_ne!(fresh.epoch(), worker_epoch, "没有停泊流就是全新的流");
        assert!(
            fresh.is_idle_for(Duration::ZERO),
            "新建的流从建立起算闲置，不继承别的流的时刻"
        );
    }

    /// 订阅者只看活着的接收端：主流、元数据、任一子 Agent 的流上有人就算有人在看
    #[test]
    fn subscribers_on_any_channel_keep_the_parked_channels_alive() {
        let mut parked = SessionChannels::fresh(AgentEventStream::new("s1", "main"));
        let worker = parked.take_member_stream("sub-1", || AgentEventStream::new("s1", "sub-1"));
        let worker_events = worker.subscribe();
        let parked = SessionChannels::collected(
            parked.main(),
            parked.metadata(),
            HashMap::from([("sub-1".to_string(), worker)]),
        );
        assert!(parked.has_subscribers(), "子 Agent 的流上有订阅者");

        drop(worker_events);
        let metadata = parked.metadata().subscribe();
        assert!(parked.has_subscribers(), "元数据通道上有订阅者");
        drop(metadata);
        let main = parked.main().subscribe();
        assert!(parked.has_subscribers(), "主 Agent 的流上有订阅者");
        drop(main);
        assert!(!parked.has_subscribers(), "接收端都没了：没人看");
    }
}
