//! 单个 Agent 的实时事件流。
//!
//! 事件只在显式订阅者之间分发；每条更新携带流 epoch 和单调序号。对话事实
//! 仍由 AgentMessageLog 持久化，实时流只负责在线过程——包括断线补发。补发环
//! 记最近发过的几条，但不在内存里存第二份大正文：工具参数与工具输出在账本里
//! 有原文（落盘先于发事件），环里只记「哪次调用」，补发时按调用 id 回账本取。
//! 取不到就整段放弃，调用方退回拿快照。

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::vocabulary::ToolArtifactRef;
use serde_json::Value;
use tokio::sync::broadcast;

use crate::agent::events::{AgentUpdate, tool_call_end_summary};
use crate::agent::tools::EventSink;
use crate::agent::tools::args::normalize_args;

const EVENT_CAPACITY: usize = 256;

/// 给断线重连的订阅者补发时，最多往回记这么多条。隔得更久的补不齐，退回拿快照
const REPLAY_CAPACITY: usize = 512;

/// 一个成员的实时流上的一条更新：它属于哪个作用域、哪个成员、在哪个纪元里
/// 排第几，加上内核事件本身。序号只在同一 epoch 内单调——重装/重连后纪元换新，
/// 序号从头开始。scope_id 是业务给的关联键，内核不解释
#[derive(Debug, Clone)]
pub struct SequencedUpdate {
    pub scope_id: String,
    pub agent_id: String,
    pub epoch: String,
    pub seq: u64,
    pub update: AgentUpdate,
}

/// 一次工具调用在账本里的两半。补发时 ToolCallBegin 取声明、ToolCallEnd 取结果，
/// 该取的那一半不在就补不出来
#[derive(Debug, Clone, Default)]
pub struct ToolCallBodies {
    /// tool_use 块：工具名与落盘的输入
    pub declaration: Option<ToolDeclaration>,
    /// tool_result 块：正文与落盘引用（是否标红事件自己带着——它就是落盘时的来源）
    pub result: Option<ToolResultBody>,
}

#[derive(Debug, Clone)]
pub struct ToolDeclaration {
    pub name: String,
    pub input: Value,
}

#[derive(Debug, Clone)]
pub struct ToolResultBody {
    pub text: String,
    pub artifact: Option<ToolArtifactRef>,
}

/// 事件流回账本取正文的入口：按调用 id 批量查。由账本门面提供
///（AgentMessageLog::tool_call_ledger），事件流不认识存储
pub type ToolCallLedger = Arc<dyn Fn(&[String]) -> HashMap<String, ToolCallBodies> + Send + Sync>;

/// 补发环里的一条。大正文在账本里有原文的事件只记定位，补发时现取；账本里
/// 没有对应记录的事件（增量、阶段、用量……）原样记着——它们本来就小
#[derive(Debug, Clone)]
enum Remembered {
    Inline(Box<AgentUpdate>),
    /// 工具调用开始：名字与参数取自账本里那条 tool_use 块
    ToolCallBegin {
        call_id: String,
        shape: ArgsShape,
    },
    /// 工具调用结束：结果摘要取自账本里那条 tool_result 块。工具给的界面摘要
    /// 账本里没有，随条目留着
    ToolCallEnd {
        call_id: String,
        summary: String,
        is_error: bool,
    },
}

#[derive(Debug, Clone)]
struct ReplayEntry {
    seq: u64,
    remembered: Remembered,
}

/// 事件里的参数在账本的 tool_use 块里长什么样。落盘时对象原样、非对象包进
/// {"_raw_arguments": …}、解析失败的留原文；事件带的是形状归一之后的参数。记下
/// 形状，补发时才知道账本里那份该怎么还原成事件里那份
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArgsShape {
    Object,
    Wrapped,
    Null,
}

impl ArgsShape {
    fn of(args: &Value) -> Self {
        if args.is_null() {
            Self::Null
        } else if args.is_object() {
            Self::Object
        } else {
            Self::Wrapped
        }
    }

    /// 账本里的输入 → 发出去的那份参数。形状归一在发事件之前做过一次，这里照原样
    /// 再做一遍：它是 (工具名, 参数) 的纯函数，同一份输入必然得到同一份结果。
    /// 账本里的形状对不上（不该发生）就还原不了
    fn restore(self, name: &str, input: &Value) -> Option<Value> {
        match self {
            Self::Null => Some(Value::Null),
            Self::Wrapped => input.get("_raw_arguments").cloned(),
            Self::Object => {
                if !input.is_object() {
                    return None;
                }
                let mut args = input.clone();
                normalize_args(name, &mut args);
                Some(args)
            }
        }
    }
}

#[derive(Clone)]
pub struct AgentEventStream {
    inner: Arc<Inner>,
}

/// 最近发过的条目与最后一次发送的时刻。记在同一把锁里：补发以这份记录的
/// 末尾为界，「上一条是什么时候发的」说的也得是同一份记录的最后一条
struct Recent {
    entries: VecDeque<ReplayEntry>,
    last_sent_at: Instant,
}

struct Inner {
    scope_id: String,
    agent_id: String,
    epoch: String,
    next_seq: AtomicU64,
    tx: broadcast::Sender<SequencedUpdate>,
    /// 最近发过的条目（序号连续），只给重连的订阅者补发用
    recent: Mutex<Recent>,
    /// 补发时回账本取工具事件正文；没有它（不落盘的场景）工具事件补不出来
    ledger: Option<ToolCallLedger>,
}

impl AgentEventStream {
    pub fn new(scope_id: impl Into<String>, agent_id: impl Into<String>) -> Self {
        Self::build(scope_id, agent_id, None)
    }

    /// 带账本入口的流：补发工具事件时按调用 id 回账本取参数与结果
    pub fn new_with_ledger(
        scope_id: impl Into<String>,
        agent_id: impl Into<String>,
        ledger: ToolCallLedger,
    ) -> Self {
        Self::build(scope_id, agent_id, Some(ledger))
    }

    fn build(
        scope_id: impl Into<String>,
        agent_id: impl Into<String>,
        ledger: Option<ToolCallLedger>,
    ) -> Self {
        let (tx, _) = broadcast::channel(EVENT_CAPACITY);
        Self {
            inner: Arc::new(Inner {
                scope_id: scope_id.into(),
                agent_id: agent_id.into(),
                epoch: uuid::Uuid::new_v4().to_string(),
                next_seq: AtomicU64::new(0),
                tx,
                recent: Mutex::new(Recent {
                    entries: VecDeque::with_capacity(REPLAY_CAPACITY),
                    last_sent_at: Instant::now(),
                }),
                ledger,
            }),
        }
    }

    pub fn epoch(&self) -> &str {
        &self.inner.epoch
    }

    pub fn last_seq(&self) -> u64 {
        self.inner.next_seq.load(Ordering::Acquire)
    }

    /// 距上一条事件过了多久（从没发过 = 流建立以来）
    pub fn idle_for(&self) -> Duration {
        self.recent().last_sent_at.elapsed()
    }

    /// 这条流闲置满 timeout：上一条事件是那么久之前发的，而且订阅者都取走了。
    /// 「正在推流」看的就是这两件事——发出的事件还有人在路上，不算闲置
    pub fn is_idle_for(&self, timeout: Duration) -> bool {
        self.idle_for() >= timeout && self.inner.tx.is_empty()
    }

    pub fn has_subscribers(&self) -> bool {
        self.inner.tx.receiver_count() > 0
    }

    /// 发送一条更新。没有订阅者属于正常情况，调用方继续执行。
    pub fn send(&self, update: AgentUpdate) -> bool {
        let seq = self.inner.next_seq.fetch_add(1, Ordering::AcqRel) + 1;
        self.remember(seq, &update);
        self.inner
            .tx
            .send(self.inner.sequenced(seq, update))
            .is_ok()
    }

    /// 记住最近发过的几条，给断线重连的订阅者补发。先记再发：补发的内容和实时流
    /// 都以这份记录的末尾为界，刚发出的这一条不会落在两边之间
    fn remember(&self, seq: u64, update: &AgentUpdate) {
        let mut recent = self.recent();
        recent.entries.push_back(ReplayEntry {
            seq,
            remembered: Remembered::remember(update),
        });
        if recent.entries.len() > REPLAY_CAPACITY {
            recent.entries.pop_front();
        }
        recent.last_sent_at = Instant::now();
    }

    pub fn subscribe(&self) -> broadcast::Receiver<SequencedUpdate> {
        self.inner.tx.subscribe()
    }

    /// 给断线重连的订阅者补发：它报上「看到第 seq 条了」，这里交回 seq 之后、到现在
    /// 为止的全部更新。纪元对不上、它要的那一条已经被挤出去、或者它报的序号比最新的
    /// 还靠后，都交回 None；环里引用的调用在账本里取不到正文，同样交回 None——
    /// 由调用方退回拿快照
    pub fn replay_since(&self, epoch: &str, seq: u64) -> Option<Vec<SequencedUpdate>> {
        if epoch != self.inner.epoch {
            return None;
        }
        let entries: Vec<ReplayEntry> = {
            let recent = self.recent();
            let last = self.inner.next_seq.load(Ordering::Acquire);
            if seq > last {
                return None;
            }
            // recent 里是连续的最近几条，最早一条的序号 = 最新序号 − 条数 + 1
            let first_kept = last - recent.entries.len() as u64 + 1;
            // 它要的下一条已经被挤出去，中间缺一段，补不了
            if seq + 1 < first_kept {
                return None;
            }
            recent
                .entries
                .iter()
                .filter(|entry| entry.seq > seq)
                .cloned()
                .collect()
        };
        // 账本正文在锁外取：读库不该让别的发送者排队
        let bodies = self.tool_calls(&entries);
        entries
            .into_iter()
            .map(|entry| self.inner.resolve(entry, &bodies))
            .collect()
    }

    /// 环里这些条目引用了哪些调用，就到账本查哪些
    fn tool_calls(&self, entries: &[ReplayEntry]) -> HashMap<String, ToolCallBodies> {
        let ids: Vec<String> = entries
            .iter()
            .filter_map(|entry| entry.remembered.call_id().map(str::to_string))
            .collect();
        match (self.inner.ledger.as_ref(), ids.is_empty()) {
            (Some(ledger), false) => ledger(&ids),
            // 没有账本入口却引用了调用：取不到，让逐条还原去报 None
            (None, false) | (_, true) => HashMap::new(),
        }
    }

    fn recent(&self) -> std::sync::MutexGuard<'_, Recent> {
        self.inner.recent.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[async_trait::async_trait]
impl EventSink for AgentEventStream {
    async fn emit(&self, update: AgentUpdate) {
        self.send(update);
    }
}

impl Inner {
    fn sequenced(&self, seq: u64, update: AgentUpdate) -> SequencedUpdate {
        SequencedUpdate {
            scope_id: self.scope_id.clone(),
            agent_id: self.agent_id.clone(),
            epoch: self.epoch.clone(),
            seq,
            update,
        }
    }

    fn resolve(
        &self,
        entry: ReplayEntry,
        bodies: &HashMap<String, ToolCallBodies>,
    ) -> Option<SequencedUpdate> {
        let update = entry.remembered.resolve(bodies)?;
        Some(self.sequenced(entry.seq, update))
    }
}

impl Remembered {
    /// 记进补发环的形态
    fn remember(update: &AgentUpdate) -> Self {
        match update {
            AgentUpdate::ToolCallBegin { id, args, .. } => Self::ToolCallBegin {
                call_id: id.clone(),
                shape: ArgsShape::of(args),
            },
            AgentUpdate::ToolCallEnd {
                id,
                summary,
                is_error,
                ..
            } => Self::ToolCallEnd {
                call_id: id.clone(),
                summary: summary.clone(),
                is_error: *is_error,
            },
            other => Self::Inline(Box::new(other.clone())),
        }
    }

    fn call_id(&self) -> Option<&str> {
        match self {
            Self::Inline(_) => None,
            Self::ToolCallBegin { call_id, .. } | Self::ToolCallEnd { call_id, .. } => {
                Some(call_id)
            }
        }
    }

    /// 还原成发出时的那条更新。账本里取不到正文就是 None：整段补发作废，调用方
    /// 退回拿快照
    fn resolve(self, bodies: &HashMap<String, ToolCallBodies>) -> Option<AgentUpdate> {
        match self {
            Self::Inline(update) => Some(*update),
            Self::ToolCallBegin { call_id, shape } => {
                let ToolDeclaration { name, input } = bodies.get(&call_id)?.declaration.as_ref()?;
                Some(AgentUpdate::ToolCallBegin {
                    id: call_id,
                    name: name.clone(),
                    args: shape.restore(name, input)?,
                })
            }
            Self::ToolCallEnd {
                call_id,
                summary,
                is_error,
            } => {
                let ToolResultBody { text, artifact } = bodies.get(&call_id)?.result.as_ref()?;
                Some(AgentUpdate::ToolCallEnd {
                    id: call_id,
                    result_summary: tool_call_end_summary(text, is_error, artifact.as_ref()),
                    summary,
                    is_error,
                })
            }
        }
    }
}

impl std::fmt::Debug for AgentEventStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentEventStream")
            .field("scope_id", &self.inner.scope_id)
            .field("agent_id", &self.inner.agent_id)
            .field("epoch", &self.inner.epoch)
            .field("last_seq", &self.last_seq())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::ledger::RunOutcome;
    use crate::agent::tools::args::model_input;
    use serde_json::json;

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
        assert_eq!(event.scope_id, "s1");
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

    /// 闲置的判据是「最近一条事件够久了，而且订阅者都取走了」：刚发出去、还没人
    /// 取走的事件不算闲置——那是正在推流
    #[test]
    fn stream_is_idle_only_once_recent_events_are_taken() {
        let stream = AgentEventStream::new("s1", "main");
        assert!(stream.is_idle_for(Duration::ZERO), "从没发过事件：闲置");

        let mut events = stream.subscribe();
        stream.send(AgentUpdate::TextDelta { text: "x".into() });
        assert!(
            !stream.is_idle_for(Duration::from_secs(3600)),
            "刚发过事件，离一小时还远"
        );
        assert!(
            !stream.is_idle_for(Duration::ZERO),
            "事件还在路上：订阅者没取走之前不算闲置"
        );

        let _ = events.try_recv().expect("事件应已送达");
        assert!(stream.is_idle_for(Duration::ZERO), "取走之后才是闲置");
    }

    /// 订阅者在场与否只看活着的接收端：会话卸载后通道停泊、没人看了就该回收
    #[test]
    fn subscribers_are_counted_while_receivers_are_alive() {
        let stream = AgentEventStream::new("s1", "main");
        assert!(!stream.has_subscribers());
        let events = stream.subscribe();
        assert!(stream.has_subscribers());
        drop(events);
        assert!(!stream.has_subscribers());
    }

    /// 环里不存工具事件的大正文：100KB 的工具输出，环里那条只记调用 id 与界面摘要；
    /// 补发时回账本取正文，补回来的与当时发出去的逐字相同
    #[test]
    fn tool_call_events_replay_from_the_ledger_without_holding_their_bodies() {
        // 账本里那次调用的两半：声明（落盘形态）与结果正文。实时路径的次序是
        // 先落盘、后发事件——这里用假账本交同样的两半
        let output = "x".repeat(100_000);
        let bodies = ToolCallBodies {
            declaration: Some(ToolDeclaration {
                name: "read_file".into(),
                input: json!({"path": "a.rs"}),
            }),
            result: Some(ToolResultBody {
                text: output.clone(),
                artifact: None,
            }),
        };
        let ledger: ToolCallLedger = std::sync::Arc::new(move |ids: &[String]| {
            ids.iter()
                .filter(|id| *id == "call-1")
                .map(|id| (id.clone(), bodies.clone()))
                .collect()
        });

        // 发出去的那两条：参数是形状归一之后的，摘要按 tool_call_end_summary 算
        let mut args = json!({"path": "a.rs"});
        normalize_args("read_file", &mut args);
        let stream = AgentEventStream::new_with_ledger("s1", "main", ledger);
        let mut live = stream.subscribe();
        stream.send(AgentUpdate::ToolCallBegin {
            id: "call-1".into(),
            name: "read_file".into(),
            args,
        });
        stream.send(AgentUpdate::ToolCallEnd {
            id: "call-1".into(),
            result_summary: tool_call_end_summary(&output, false, None),
            summary: "读取 a.rs".into(),
            is_error: false,
        });
        let sent = [
            live.try_recv().expect("第一条已送达"),
            live.try_recv().expect("第二条已送达"),
        ];
        assert!(
            matches!(
                &sent[1].update,
                AgentUpdate::ToolCallEnd { result_summary, .. }
                    if result_summary == &"x".repeat(16_000)
            ),
            "前提：发出去的摘要就是截断到 16KB 的工具输出"
        );

        let replayed = stream
            .replay_since(stream.epoch(), 0)
            .expect("账本里有正文，补得回来");
        assert_eq!(
            format!("{replayed:?}"),
            format!("{sent:?}"),
            "补回来的与发出去的逐条相同"
        );
        assert!(
            std::mem::size_of::<ReplayEntry>() <= 64,
            "环里一条只占定位那么大，与正文长短无关：{} 字节",
            std::mem::size_of::<ReplayEntry>()
        );
    }

    /// 三种参数形状都还原得回去：对象（事件里是形状归一之后的）、非对象（账本里
    /// 包了一层）、解析失败（事件带 Null，账本里是原文）
    #[test]
    fn tool_call_begin_args_restore_from_every_persisted_shape() {
        // 账本里三条声明的落盘形态：对象原样、非对象包进 _raw_arguments、解析失败的留原文
        let persisted = |id: &str, name: &str, raw: &str| {
            (
                id.to_string(),
                ToolDeclaration {
                    name: name.into(),
                    input: model_input(raw),
                },
            )
        };
        let declarations = vec![
            persisted("obj", "read_file", r#"{"path":"a.rs"}"#),
            persisted("wrapped", "shell_exec", "[1,2]"),
            persisted("null", "shell_exec", r#"{"command":"a"#),
        ];
        let ledger: ToolCallLedger = std::sync::Arc::new(move |ids: &[String]| {
            ids.iter()
                .filter_map(|id| {
                    declarations
                        .iter()
                        .find(|(declaration_id, _)| declaration_id == id)
                        .map(|(_, declaration)| {
                            (
                                id.clone(),
                                ToolCallBodies {
                                    declaration: Some(declaration.clone()),
                                    result: None,
                                },
                            )
                        })
                })
                .collect()
        });
        let stream = AgentEventStream::new_with_ledger("s1", "main", ledger);
        let sent = [
            AgentUpdate::ToolCallBegin {
                id: "obj".into(),
                name: "read_file".into(),
                args: json!({"files": [{"path": "a.rs"}]}),
            },
            AgentUpdate::ToolCallBegin {
                id: "wrapped".into(),
                name: "shell_exec".into(),
                args: json!([1, 2]),
            },
            AgentUpdate::ToolCallBegin {
                id: "null".into(),
                name: "shell_exec".into(),
                args: Value::Null,
            },
        ];
        for update in &sent {
            stream.send(update.clone());
        }

        let replayed = stream
            .replay_since(stream.epoch(), 0)
            .expect("三种形状都补得回来");
        let replayed: Vec<AgentUpdate> = replayed.into_iter().map(|event| event.update).collect();
        assert_eq!(
            format!("{replayed:?}"),
            format!("{sent:?}"),
            "补回来的参数与发出去的逐条相同"
        );
    }

    /// 账本里取不到就整段放弃：没有账本入口的流，或那次调用已经不在账本里
    #[test]
    fn replay_gives_up_when_the_ledger_cannot_supply_the_bodies() {
        let end = AgentUpdate::ToolCallEnd {
            id: "call-x".into(),
            result_summary: "gone".into(),
            summary: String::new(),
            is_error: false,
        };

        let bare = AgentEventStream::new("s1", "main");
        bare.send(end.clone());
        assert!(
            bare.replay_since(bare.epoch(), 0).is_none(),
            "没有账本入口：工具事件补不出来"
        );

        let empty: ToolCallLedger = std::sync::Arc::new(|_: &[String]| HashMap::new());
        let stream = AgentEventStream::new_with_ledger("s1", "main", empty);
        stream.send(end);
        assert!(
            stream.replay_since(stream.epoch(), 0).is_none(),
            "账本里没有这次调用：退回快照"
        );
    }
}
