//! NoticeBus — 会话的收件箱：作业 / 工具 / 定时器的生产者 → 会话通知循环
//!
//! 框架（core 的 background）只产出「哪个作业到了哪种状态」的事实；投给谁、
//! 是否唤醒、怎么排进队列是会话的事，在这里决定。完成通知与定时唤醒共用
//! 一条通道：它们之间有先后可观察，分两条通道顺序就乱了

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use wem_agent_core::agent::background::{
    BackgroundNotice, BackgroundNoticeKind, BackgroundNotify, BackgroundTask,
};
use wem_agent_core::agent::inbox::InboundSource;
use wem_agent_core::agent::ledger::{LedgerMessage, MessageSender};
use wem_agent_core::agent::prompt_text::PromptText;
use wem_agent_core::vocabulary::ContentBlock;

use super::MAIN_AGENT_ID;

/// Session 内通知（tasks/tools/timer 的生产者 → Session 通知循环）。
///
/// text 只放正文——模型侧的来源前缀（[task …] / [timer] / [sub agent …]）
/// 由 source.label() 统一生成，生产者不各自拼写；
/// source 决定队列优先级与默认的唤醒行为；静默保底提醒显式覆盖唤醒位。
pub struct Notice {
    /// 通知目标 agent；None 表示主 agent
    pub target_agent_id: Option<String>,
    pub text: String,
    /// 来源：决定模型侧前缀、队列优先级与界面渲染（是否进对话流）
    pub source: InboundSource,
    /// 空闲时是否启动一轮。通常与 source 一致；静默保底提醒例外——
    /// 它仍是任务进度来源，但必须主动唤醒 agent 才能起到兜底作用。
    wakes: bool,
}

impl Notice {
    /// 用户（或主 agent 代用户）发给某个 agent 的消息
    pub fn user(text: String) -> Self {
        Self {
            target_agent_id: None,
            text,
            source: InboundSource::User,
            wakes: true,
        }
    }

    /// 作业完成 / 失败 / 取消 / 超时：回给发起该作业的 agent（主 agent 记 None）
    pub fn task(owner: &str, task_id: &str, text: String) -> Self {
        Self {
            target_agent_id: (owner != MAIN_AGENT_ID).then(|| owner.to_string()),
            text,
            source: InboundSource::Task {
                id: task_id.to_string(),
            },
            wakes: true,
        }
    }

    /// 子 agent 交回主 agent 的汇报
    pub fn sub_agent_report(agent_id: &str, name: String, text: String) -> Self {
        Self {
            target_agent_id: Some(MAIN_AGENT_ID.to_string()),
            text,
            source: InboundSource::SubAgent {
                id: agent_id.to_string(),
                name,
            },
            wakes: true,
        }
    }

    /// 作业周期进度：同样回给发起该作业的 agent（主 agent 记 None）。
    /// 与完成通知的区别只在 source——它不唤醒空闲 agent（见 InboundSource::wakes），
    /// 所以内容会留在队列里，等下一次本来就要动起来时在边界被看到
    pub fn task_progress(owner: &str, task_id: &str, text: String) -> Self {
        Self {
            target_agent_id: (owner != MAIN_AGENT_ID).then(|| owner.to_string()),
            text,
            source: InboundSource::TaskProgress {
                id: task_id.to_string(),
            },
            wakes: false,
        }
    }

    /// 作业长时间没有进度到达：仍按进度消息记录，但主动唤醒 agent。
    /// 周期进度若也唤醒，会把任务通知变成自激循环；静默保底提醒每次只隔
    /// 30 分钟，目的正是让模型发现“任务还活着但可能卡住了”。
    pub fn task_attention(owner: &str, task_id: &str, text: String) -> Self {
        Self {
            target_agent_id: (owner != MAIN_AGENT_ID).then(|| owner.to_string()),
            text,
            source: InboundSource::TaskProgress {
                id: task_id.to_string(),
            },
            wakes: true,
        }
    }

    /// 定时唤醒
    pub fn timer(target_agent_id: Option<String>, text: String) -> Self {
        Self {
            target_agent_id,
            text,
            source: InboundSource::Timer,
            wakes: true,
        }
    }

    /// 系统提示（错误 / 环境变化 / 收尾闸门）
    pub fn system(target_agent_id: Option<String>, text: String) -> Self {
        Self {
            target_agent_id,
            text,
            source: InboundSource::System,
            wakes: true,
        }
    }

    pub fn wakes(&self) -> bool {
        self.wakes
    }

    /// 通知 → 注入消息：来源标签打头（label 为空则原文），消息身份
    ///（种类 + 发送者）由来源定。主 agent（inject_and_start）与子 agent
    ///（deliver_to_sub_agent）两条投递路径共用——标签拼写与消息形态只此一份
    pub fn to_message(&self) -> LedgerMessage {
        let label = self.source.label();
        let text = if label.is_empty() {
            self.text.clone()
        } else {
            format!("{label} {}", self.text)
        };
        // 来源 → 消息身份。客户端那份同名映射在 wem-protocol 的
        // InboundSource::message（实时投影用）：两侧各一份，规则一致
        match &self.source {
            InboundSource::User => LedgerMessage::user_blocks(
                MessageSender::agent(MAIN_AGENT_ID),
                vec![ContentBlock::Text { text }],
            ),
            InboundSource::Task { id } => {
                LedgerMessage::notice(MessageSender::new(format!("task:{id}")), text)
            }
            InboundSource::TaskProgress { id } => {
                LedgerMessage::notice(MessageSender::new(format!("task-progress:{id}")), text)
            }
            InboundSource::SubAgent { id, .. } => {
                LedgerMessage::sub_agent(MessageSender::agent(id), text)
            }
            InboundSource::Timer => LedgerMessage::notice(MessageSender::new("timer"), text),
            InboundSource::System => LedgerMessage::notice(MessageSender::new("system"), text),
        }
    }
}

/// 会话的收件箱：一条通道、一笔「未送达」的账、一串没到点的定时提醒
pub struct NoticeBus {
    owner_session_id: String,
    notify_tx: mpsc::UnboundedSender<Notice>,
    receiver: tokio::sync::Mutex<Option<NoticeReceiver>>,
    /// 已投递、通知循环还没取走的条数。通道自己不暴露队列长度，而卸载门检
    /// 要知道「完成通知排着没人消费」——这笔账由投递端加、接收端减
    undelivered: Arc<AtomicUsize>,
    /// 还没到点的定时提醒（timer 工具设的）。它们不是执行单元——没有输出、不进
    /// 任务清单——但占着「这个会话还有事没发生」：卸载门检要知道它们在
    wakeups: Mutex<TaskTracker>,
}

impl NoticeBus {
    pub fn new(owner_session_id: String) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let undelivered = Arc::new(AtomicUsize::new(0));
        Self {
            owner_session_id,
            notify_tx: tx,
            receiver: tokio::sync::Mutex::new(Some(NoticeReceiver {
                receiver: rx,
                undelivered: undelivered.clone(),
            })),
            undelivered,
            wakeups: Mutex::new(TaskTracker::new()),
        }
    }

    /// 一次性交出通知接收端（所属 Session 的通知循环拿走）
    pub async fn take_receiver(&self) -> Option<NoticeReceiver> {
        self.receiver.lock().await.take()
    }

    /// 发通知（本 Session 的通知循环消费 → 注入/唤醒主 Agent）。
    /// 完成通知必须保序到达；接收端已关闭时登记表仍保留最终状态。
    pub fn notify(&self, notice: Notice) {
        dispatch(
            &self.notify_tx,
            &self.undelivered,
            &self.owner_session_id,
            notice,
        );
    }

    /// 定时投递：after 之后把 notice 送进通知总线；cancel 先到（会话销毁）就不投。
    /// 到点之前它是这个会话的一笔未了之事，见 has_pending_notices
    pub fn notify_after(&self, after: Duration, notice: Notice, cancel: CancellationToken) {
        let tx = self.notify_tx.clone();
        let undelivered = self.undelivered.clone();
        let owner_session_id = self.owner_session_id.clone();
        self.wakeups
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .spawn(async move {
                tokio::select! {
                    _ = cancel.cancelled() => {}
                    _ = tokio::time::sleep(after) => {
                        dispatch(&tx, &undelivered, &owner_session_id, notice);
                    }
                }
            });
    }

    /// 通知总线上还有没送达的东西：投了还没被通知循环取走的，或定时提醒还没到点的。
    /// 都只在内存里——卸载门检据此不放行
    pub fn has_pending_notices(&self) -> bool {
        self.undelivered.load(Ordering::Acquire) > 0
            || !self
                .wakeups
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
    }
}

/// 框架的通知事实 → 收件箱：主 agent 的作业折成「投主 agent」（None），
/// 三种状态各走各的来源（完成唤醒、进度不唤醒、静默提醒唤醒）
impl BackgroundNotify for NoticeBus {
    fn notify(&self, notice: BackgroundNotice) {
        let notice = match notice.kind {
            BackgroundNoticeKind::Finished => {
                Notice::task(&notice.owner, &notice.task_id, notice.text)
            }
            BackgroundNoticeKind::Progress => {
                Notice::task_progress(&notice.owner, &notice.task_id, notice.text)
            }
            BackgroundNoticeKind::Attention => {
                Notice::task_attention(&notice.owner, &notice.task_id, notice.text)
            }
        };
        NoticeBus::notify(self, notice);
    }
}

/// 通知总线的接收端（所属 Session 的通知循环拿着它）。取走一条就销一笔「未送达」
/// 的账——卸载门检据此知道完成通知已经有人接手
pub struct NoticeReceiver {
    receiver: mpsc::UnboundedReceiver<Notice>,
    undelivered: Arc<AtomicUsize>,
}

impl NoticeReceiver {
    pub async fn recv(&mut self) -> Option<Notice> {
        let taken = self.receiver.recv().await;
        self.settle(taken.is_some());
        taken
    }

    pub fn try_recv(&mut self) -> Result<Notice, mpsc::error::TryRecvError> {
        let taken = self.receiver.try_recv();
        self.settle(taken.is_ok());
        taken
    }

    /// 取走一条就销一笔账：总线上「还没人接手」的条数减一
    fn settle(&self, taken: bool) {
        if taken {
            self.undelivered.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// 一条通知入总线。先记账再投递：投递与「有没有人在路上」之间不留一个
/// 「已投出去、账上还没有」的窗口。接收端没了就销账、留痕，不中断
fn dispatch(
    tx: &mpsc::UnboundedSender<Notice>,
    undelivered: &AtomicUsize,
    owner_session_id: &str,
    notice: Notice,
) {
    tracing::debug!(
        session = %owner_session_id,
        source = ?notice.source,
        text = %notice.text,
        "任务通知入总线"
    );
    undelivered.fetch_add(1, Ordering::AcqRel);
    if let Err(error) = tx.send(notice) {
        undelivered.fetch_sub(1, Ordering::AcqRel);
        // 接收端没了 = 这个会话此后收不到任何任务完成通知。静默丢弃会让
        // 模型只能靠轮询发现结果，必须留痕——而且要能看出是哪条任务的
        // 通知（来源标签里带 task id）、为什么丢
        tracing::warn!(
            session = %owner_session_id,
            source = %error.0.source.label(),
            reason = "通知接收端已关闭（会话通知循环已退出）",
            "任务通知未送达，已被丢弃"
        );
    }
}

/// 退休中断说明：把即将被中断的作业列成一条消息。措辞经 prompt，
/// 列举与消息形态在这里；返回 None = 没有在跑的作业，不需要交代。
pub fn interruption_notice(
    running: &[Arc<BackgroundTask>],
    prompt: &dyn PromptText,
) -> Option<LedgerMessage> {
    let lines: Vec<wem_agent_core::agent::prompt_text::TaskLine<'_>> = running
        .iter()
        // 每条都带 id：重跑与 task_output 靠它认任务，光有摘要认不出来
        .map(|task| wem_agent_core::agent::prompt_text::TaskLine {
            summary: &task.summary,
            id: &task.id,
        })
        .collect();
    prompt
        .task_interruption(&lines)
        .map(|text| LedgerMessage::notice(MessageSender::new("system"), text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wem_agent_core::agent::background::{
        BackgroundKind, BackgroundRegistry, BackgroundSpawn, BackgroundStatus,
    };

    fn test_bus() -> (Arc<BackgroundRegistry>, Arc<NoticeBus>) {
        let bus = Arc::new(NoticeBus::new(String::new()));
        let registry = Arc::new(BackgroundRegistry::new(
            Arc::new(|| {}),
            bus.clone(),
            Arc::new(crate::agent::sessions::prompt_text::DefaultPrompt),
        ));
        (registry, bus)
    }

    fn spawn_spec(owner: &str, summary: &str) -> BackgroundSpawn {
        BackgroundSpawn {
            agent_id: owner.into(),
            kind: BackgroundKind::background_command(),
            summary: summary.into(),
            output: None,
            stop: None,
            deadline: None,
        }
    }

    /// 完成通知回给作业的发起者：子 agent 起的后台作业必须通知子 agent。
    /// 固定投主 agent 时，结束等待的子 agent 永远不会被唤醒（它的结果丢失）
    #[tokio::test]
    async fn finish_notifies_the_owner_agent() {
        let (registry, bus) = test_bus();
        let mut rx = bus.take_receiver().await.unwrap();

        let sub_guard = registry.clone().spawn(spawn_spec("sub-1", "cargo test"));
        sub_guard.finish(BackgroundStatus::Done { exit: Some(0) }, "done".into());
        let notice = rx.recv().await.expect("子 agent 应收到通知");
        assert_eq!(
            notice.target_agent_id.as_deref(),
            Some("sub-1"),
            "通知应回给发起它的子 agent"
        );

        let main_guard = registry.clone().spawn(spawn_spec("main", "cargo build"));
        main_guard.finish(BackgroundStatus::Done { exit: Some(0) }, "done".into());
        let notice = rx.recv().await.expect("主 agent 应收到通知");
        assert_eq!(notice.target_agent_id, None, "主 agent 的作业用 None 路由");
    }

    /// 框架的三种事实各走各的来源：进度不唤醒、静默提醒唤醒、完成唤醒
    #[tokio::test]
    async fn notice_kinds_map_to_sources_and_wake_rules() {
        let (_registry, bus) = test_bus();
        let mut rx = bus.take_receiver().await.unwrap();
        BackgroundNotify::notify(
            bus.as_ref(),
            BackgroundNotice {
                owner: "main".into(),
                task_id: "t".into(),
                kind: BackgroundNoticeKind::Progress,
                text: "一半了".into(),
            },
        );
        BackgroundNotify::notify(
            bus.as_ref(),
            BackgroundNotice {
                owner: "main".into(),
                task_id: "t".into(),
                kind: BackgroundNoticeKind::Attention,
                text: "还活着".into(),
            },
        );
        let progress = rx.recv().await.unwrap();
        assert!(!progress.wakes(), "周期进度不唤醒空闲 agent");
        assert!(matches!(
            progress.source,
            InboundSource::TaskProgress { .. }
        ));
        let attention = rx.recv().await.unwrap();
        assert!(attention.wakes(), "静默保底提醒必须唤醒");
        assert!(matches!(
            attention.source,
            InboundSource::TaskProgress { .. }
        ));
    }

    /// 退休中断说明：指明是哪个任务、并说明为什么没有结果
    #[test]
    fn interruption_notice_lists_tasks_and_reason() {
        let (registry, _bus) = test_bus();
        let _guard = registry.clone().spawn(spawn_spec("main", "cargo test"));
        let running = registry.running();
        let prompt = crate::agent::sessions::prompt_text::DefaultPrompt;
        let message = interruption_notice(&running, &prompt).expect("有任务就该有说明");
        let text = message.text_content().unwrap_or_default();
        assert_eq!(
            message.kind(),
            wem_agent_core::agent::ledger::MessageKind::Notice
        );
        assert!(text.contains("被中断"), "{text}");
        assert!(text.contains("cargo test"), "说明要指明是哪个任务: {text}");
        assert!(
            text.contains(&format!("- cargo test（{}）", running[0].id)),
            "每条带 id，重跑与 task_output 靠它认任务: {text}"
        );
        assert!(
            interruption_notice(&[], &prompt).is_none(),
            "没有任务时不需要交代"
        );
    }

    /// 定时提醒到点之前是这个会话的未了之事：总线上看得到它；到点投递，
    /// 会话销毁（cancel）则不投。卸载门检靠它才知道「还有提醒没到点」
    #[tokio::test]
    async fn scheduled_wakeup_is_pending_until_it_fires_or_is_cancelled() {
        let bus = NoticeBus::new(String::new());
        let mut rx = bus.take_receiver().await.unwrap();
        assert!(!bus.has_pending_notices(), "空总线没有未送达的东西");

        bus.notify_after(
            Duration::from_millis(20),
            Notice::timer(None, "回来看构建".into()),
            CancellationToken::new(),
        );
        assert!(bus.has_pending_notices(), "没到点的提醒算未送达");

        let fired = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("到点应投递")
            .expect("通道开");
        assert_eq!(fired.text, "回来看构建");
        tokio::time::timeout(Duration::from_secs(2), async {
            while bus.has_pending_notices() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("投递完任务退出，总线回到空闲");

        let cancel = CancellationToken::new();
        bus.notify_after(
            Duration::from_secs(3600),
            Notice::timer(None, "不会到点".into()),
            cancel.clone(),
        );
        cancel.cancel();
        tokio::time::timeout(Duration::from_secs(2), async {
            while bus.has_pending_notices() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("会话销毁：提醒随之撤销");
        assert!(rx.try_recv().is_err(), "被撤销的提醒不投递");
    }
}
