//! 任务子系统的会话侧：通知泵、任务终止 / 输出读取、退休前的交代
//!
//! 变化的理由：后台任务怎么把结果送回会话、会话怎么把「终止 / 看输出」送回
//! 任务——这条边界的形状随任务子系统变。泵的结构纪律：外层循环只管活着
//!（取消、总线关闭、会话释放各留一条 warn），单条通知的投递失败或 panic
//! 只影响那一条。

use std::sync::Arc;

use wem_protocol::wire::agent::snapshot::TaskOutputResult;

use crate::agent::ledger::HistoryWrite;
use crate::agent::tasks::Notice;

use super::state::Session;

impl Session {
    /// 通知泵：消费本会话任务总线，把每条通知投递给所属 agent。
    ///
    /// 结构分两层：外层循环的唯一职责是「活着」——只有取消、总线关闭、
    /// Session 释放才退出（各留一条 warn）；单条通知的投递失败或 panic
    /// 都只影响那一条（deliver_one_notice 内部消化）。此前没有这层边界：
    /// 一次投递 panic 会无声杀死整个泵，之后所有完成通知都在总线上被
    /// 丢弃——实拍症状是反复出现「任务通知无接收端」而退出日志一条没有
    pub(crate) fn start_task_notifications(self: &Arc<Self>) {
        let tasks = self.execution.tasks.clone();
        let cancel = self.task_notifications_cancel.clone();
        let session = Arc::downgrade(self);
        tokio::spawn(async move {
            let Some(mut notices) = tasks.take_receiver().await else {
                tracing::warn!("通知接收端已被取走：本会话将收不到任务完成通知");
                return;
            };
            loop {
                let notice = tokio::select! {
                    _ = cancel.cancelled() => {
                        tracing::warn!("任务通知循环被取消：本会话不再消费通知");
                        break;
                    }
                    notice = notices.recv() => match notice {
                        Some(notice) => notice,
                        None => {
                            tracing::warn!("任务通知总线关闭：本会话不再消费通知");
                            break;
                        }
                    },
                };
                let Some(session) = session.upgrade() else {
                    tracing::warn!("任务通知循环退出：Session 已释放");
                    break;
                };
                session.deliver_one_notice(notice).await;
            }
        });
    }

    /// 一条通知的完整投递（泵的循环体）：路由 + 注入。
    ///
    /// 显示路径只有一条：泵内每条通知都会注入某个 agent 的队列
    ///（inject_notice → deliver），客户端经 InputQueued（排队区）/
    /// InputClaimed → 消息投影（对话流）看到它——此处再广播 SystemNotice
    /// 就是同一事实两条显示路（ℹ 一条、投影一条，子 agent 汇报曾双显），
    /// 且广播恒发主 agent 流、与注入目标脱钩。SystemNotice 只保留给不进
    /// 任何队列的纯广播（loop_runner 的容灾切换/压缩停滞警告、回退回执）。
    ///
    /// panic 隔离与工具执行（tool_executor）同一套纪律：投递路径上任何
    /// 一处炸掉都转成带原因的 ERROR 后返回，泵继续消费下一条——
    /// 这也让下一次 panic 第一次变得可诊断
    async fn deliver_one_notice(self: &Arc<Self>, notice: Notice) {
        // 投递失败要能看出是哪条通知没送到（来源标签带 task id）
        let source = notice.source.label();
        match futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(
            self.inject_notice(notice),
        ))
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(
                    session = %self.id,
                    %source,
                    %error,
                    "任务通知未送达"
                );
            }
            Err(payload) => {
                let reason = crate::agent::runtime::loop_runner::panic_message(&payload);
                tracing::error!(
                    session = %self.id,
                    %source,
                    %reason,
                    "任务通知注入 panic：已隔离，泵继续运行"
                );
            }
        }
    }

    pub(crate) fn stop_task_notifications(&self) {
        self.task_notifications_cancel.cancel();
    }

    // ─── 任务操作（终止 / 读输出）────────────────

    /// 终止长任务（/agents 面板的终止键；与模型侧 task_terminate 同一停止入口——
    /// 登记行自带 stop，工具域与 UI 不按种类分派）
    pub async fn terminate_task(&self, task_id: &str) -> Result<bool, String> {
        let _lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能终止任务".to_string())?;
        let row = self
            .execution
            .tasks
            .find(task_id)
            .ok_or_else(|| format!("任务不存在：{task_id}"))?;
        if row.status.is_terminal() {
            return Ok(false); // 已结束：幂等空操作
        }
        match &row.stop {
            Some(stop) => Ok(stop.stop().await),
            None => Err("该任务没有停止入口".to_string()),
        }
    }

    /// 读长任务输出（观察视图的查看入口；与模型侧 task_output 同一读入口）。
    /// offset = None 从头读（首拉）；Some(n) 从第 n 字符起（增量）。
    /// 输出源各按自身语义：文件按偏移跳过、存档给当前尾部
    pub async fn read_task_output(
        &self,
        task_id: &str,
        offset: Option<usize>,
    ) -> Result<TaskOutputResult, String> {
        let row = self
            .execution
            .tasks
            .find(task_id)
            .ok_or_else(|| format!("任务不存在：{task_id}"))?;
        match &row.output {
            Some(src) => {
                let output = src.read(offset).await;
                let has_output = output.is_some();
                Ok(TaskOutputResult {
                    output: output.unwrap_or_default(),
                    has_output,
                })
            }
            None => Err("该任务没有可读输出".to_string()),
        }
    }

    // ─── 退休前的交代 ───────────────────────────

    /// daemon 退休前的交代：把仍在跑的后台任务写成一条历史消息。
    ///
    /// 进程一退，这些任务的监视就断了，下次启动只会看到 interrupted 状态位——
    /// 状态位不进上下文，模型因此只知道「任务没了」，不知道为什么。
    /// 这条消息补上原因，让下一轮能自己决定要不要重跑。返回写入的任务数。
    pub fn note_tasks_interrupted_by_retirement(&self) -> usize {
        let running = self.execution.tasks.running();
        let Some(message) = crate::agent::tasks::interruption_notice(&running) else {
            return 0;
        };
        match self
            .agent_message_log()
            .write(&HistoryWrite::Message(message))
        {
            Ok(()) => running.len(),
            Err(error) => {
                tracing::warn!(session = %self.id, %error, "退休前写后台任务中断说明失败");
                0
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use wem_protocol::wire::agent::config::AgentConfig;

    use crate::agent::sessions::registry::SessionRegistry;

    #[tokio::test]
    async fn task_notice_is_consumed_only_by_owning_session() {
        let mgr = SessionRegistry::new();
        let first = mgr
            .create_session(AgentConfig::default())
            .expect("create first session");
        let second = mgr
            .create_session(AgentConfig::default())
            .expect("create second session");
        let mut first_events = mgr
            .get_event_sender(&first)
            .expect("first event channel")
            .subscribe();
        let mut second_events = mgr
            .get_event_sender(&second)
            .expect("second event channel")
            .subscribe();

        mgr.get_session(&first)
            .unwrap()
            .execution
            .tasks
            // 系统提示来源：验证通知只被所属会话消费。到达信号是 InputQueued
            //（注入队列即发出）——SystemNotice 只留给不进队列的纯广播
            .notify(crate::agent::tasks::Notice::system(
                None,
                "first finished".into(),
            ));

        let mut saw_notice = false;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while tokio::time::Instant::now() < deadline {
            let Ok(event) = tokio::time::timeout_at(deadline, first_events.recv()).await else {
                break;
            };
            let event = event.expect("event channel open");
            if matches!(
                &event.event,
                wem_protocol::wire::agent::event::AgentEvent::InputQueued { text, .. }
                    if text.contains("first finished")
            ) {
                saw_notice = true;
                break;
            }
        }
        assert!(saw_notice, "注入通知应以 InputQueued 到达所属会话");
        assert!(
            second_events.try_recv().is_err(),
            "notice leaked into another session"
        );
    }

    /// 机器事件（任务完成 / 定时唤醒）进上下文但不进对话流——通知循环
    /// 不广播 SystemNotice，人类不想在对话里读到这类噪音
    #[tokio::test]
    async fn machine_notices_stay_out_of_chat_events() {
        let mgr = SessionRegistry::new();
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        let mut events = mgr
            .get_event_sender(&id)
            .expect("session event channel")
            .subscribe();

        mgr.get_session(&id)
            .unwrap()
            .execution
            .tasks
            .notify(crate::agent::tasks::Notice::task(
                "main",
                "t1",
                "build ok".into(),
            ));

        // 注入会起轮，状态机也会产生事件；只断言「没有对话流通知」——
        // 任务完成不该以 SystemNotice 的形式出现在对话区
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(300);
        while let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) {
            match tokio::time::timeout(remaining, events.recv()).await {
                Ok(Ok(event)) => assert!(
                    !matches!(
                        event.event,
                        wem_protocol::wire::agent::event::AgentEvent::SystemNotice { ref text }
                            if text.contains("build ok")
                    ),
                    "任务完成通知不应广播到对话流"
                ),
                _ => break,
            }
        }
    }
}
