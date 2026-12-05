//! BackgroundNotifier — 作业跑完之前让 agent 知道它还在动
//!
//! 两档通知（间隔推送 / 静默保底提醒）共用同一个定时器；定时器只在作业
//! 活着时存在，句柄 drop 即停拍。它不发终态通知，终态在 settle。

use std::sync::Arc;

use super::output::OutputChannel;
use super::registry::BackgroundRegistry;
use super::task::{BackgroundNotice, BackgroundNoticeKind};

/// 保底提醒间隔：作业连续这么久没有任何通知送达 agent，就唤醒它一次。
///
/// 防的不是作业失败（那有终态通知），而是「作业还活着、双方却失联」——
/// 一条挂住的后台命令可以几小时不吐一个字，没有这一档，agent 与用户
/// 都只能干等。它只提醒，不终止：要不要停由 agent 自己决定
const SILENCE_REMINDER: std::time::Duration = std::time::Duration::from_secs(30 * 60);

/// 进度通知里携带的输出尾部长度。两档进度通知截的是同一份东西——「还在动、
/// 正在产出什么」要给 agent 看多少字。这是通知的排版事实，住在写通知的人这里；
/// 输出聚合只管按调用方要的长度取尾
const PROGRESS_TAIL_CHARS: usize = 1200;

/// 后台作业的两档通知节拍，共用同一个循环。
///
/// 两档是同一件事的两面——在作业跑完之前让 agent 知道它在干什么：间隔推送
/// （调用方指定才开）说明「还在动，进展到哪」，保底提醒（恒定开启）说明
/// 「它还活着，但很久没有动静了」。任一档送达都重置两档计时：刚说过话就
/// 不该立刻再被催一次。没有终态语义，所以不进监视用的 select，而是自己
/// 一个任务；句柄 drop 即停拍（RAII），否则作业收尾后还会继续往上下文里发
pub struct BackgroundNotifier(tokio::task::JoinHandle<()>);

impl Drop for BackgroundNotifier {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl BackgroundNotifier {
    /// 起节拍。report_every 为 None（未开启间隔推送）时仍然起——保底提醒
    /// 是恒定那一档，与调用方是否设置间隔无关
    pub fn start(
        report_every: Option<std::time::Duration>,
        output: OutputChannel,
        registry: Arc<BackgroundRegistry>,
        owner: String,
        task_id: String,
    ) -> Self {
        Self::start_with(
            SILENCE_REMINDER,
            report_every,
            output,
            registry,
            owner,
            task_id,
        )
    }

    /// 节拍本体。静默阈值作为参数，测试才能用毫秒级窗口验证同一套逻辑
    fn start_with(
        silence: std::time::Duration,
        report_every: Option<std::time::Duration>,
        output: OutputChannel,
        registry: Arc<BackgroundRegistry>,
        owner: String,
        task_id: String,
    ) -> Self {
        Self(tokio::spawn(async move {
            let clock = std::time::Instant::now();
            // 已报告过的累计输出量：与新读数相等即「这一拍没动静」
            let mut reported_len = 0usize;
            // 两个绝对截止时刻。用截止时刻而不是「循环里重新 sleep」，是因为
            // 空拍（到点了但没有新输出）不该重置静默计时——否则设了间隔推送
            // 的任务一旦挂住，保底提醒永远等不到
            let mut next_report = report_every.map(|every| clock + every);
            let mut next_reminder = clock + silence;
            loop {
                let wake_at = match next_report {
                    Some(report) => report.min(next_reminder),
                    None => next_reminder,
                };
                tokio::time::sleep_until(tokio::time::Instant::from_std(wake_at)).await;
                let now = std::time::Instant::now();
                if next_report.is_some_and(|report| now >= report) {
                    // 有新增输出落到磁盘才报：没动静的任务反复报「还是没动静」
                    // 只是噪音；写盘失败的留痕在 write_error，终态通知会说
                    let tail = output
                        .progress_if_new(&mut reported_len, PROGRESS_TAIL_CHARS)
                        .await;
                    if let Some(tail) = tail {
                        registry.notify(BackgroundNotice {
                            owner: owner.clone(),
                            task_id: task_id.clone(),
                            kind: BackgroundNoticeKind::Progress,
                            text: registry
                                .prompt()
                                .background_progress(&human_elapsed(clock.elapsed()), &tail),
                        });
                        // 送达才重置静默计时（空拍不算说过话）
                        next_reminder = now + silence;
                    }
                    next_report = report_every.map(|every| now + every);
                }
                if now >= next_reminder {
                    let tail = output.tail_text(PROGRESS_TAIL_CHARS).await;
                    registry.notify(BackgroundNotice {
                        owner: owner.clone(),
                        task_id: task_id.clone(),
                        kind: BackgroundNoticeKind::Attention,
                        text: registry
                            .prompt()
                            .background_silent(&human_elapsed(clock.elapsed()), &tail),
                    });
                    next_reminder = now + silence;
                }
            }
        }))
    }
}

/// 已运行时长的可读写法（进度报告里的一句话）：不足一分钟报秒，超过带分钟
fn human_elapsed(elapsed: std::time::Duration) -> String {
    let secs = elapsed.as_secs();
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m{}s", secs / 60, secs % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{RecordingNotify, TestPrompt};

    /// 保底提醒：静默满阈值提醒一次，继续静默在下一个阈值再提醒。
    /// 提醒自己也会重置计时，所以不会连发
    #[tokio::test]
    async fn silence_reminder_fires_on_threshold_and_repeats() {
        let sink = RecordingNotify::default();
        let registry = Arc::new(BackgroundRegistry::new(
            Arc::new(|| {}),
            Arc::new(sink.clone()),
            Arc::new(TestPrompt::default()),
        ));
        // 落盘出口只是让通道能报进度：这里不关心字节去哪
        struct NullStore;

        #[async_trait::async_trait]
        impl super::super::output::OutputStore for NullStore {
            async fn open(&self, _: &[u8]) -> Result<(), String> {
                Ok(())
            }
            async fn append(&self, _: &[u8]) -> Result<(), String> {
                Ok(())
            }
            async fn close(&self) -> Result<(), String> {
                Ok(())
            }
        }

        let channel = OutputChannel::new(
            Arc::new(NullStore),
            Arc::new(|text: &str| text.to_string()),
            None,
        );
        let silence = std::time::Duration::from_millis(60);
        let _ticker = BackgroundNotifier::start_with(
            silence,
            None,
            channel,
            registry,
            "main".to_string(),
            "task-1".to_string(),
        );

        let started = std::time::Instant::now();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while sink.notices().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("保底提醒应到达");
        let first = sink.notices()[0].clone();
        assert_eq!(
            first.kind,
            BackgroundNoticeKind::Attention,
            "静默保底提醒必须唤醒 agent"
        );
        assert_eq!(first.task_id, "task-1");
        assert!(
            started.elapsed() >= silence,
            "不该在静默阈值之前提醒：{:?}",
            started.elapsed()
        );

        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while sink.notices().len() < 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("继续静默应在下一个阈值再提醒");
        assert_eq!(sink.notices()[1].kind, BackgroundNoticeKind::Attention);
    }
}
