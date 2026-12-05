//! BackgroundHandoff — 前台交接：结果交回前台还是转后台，只在这里判一次
//!
//! 前台工具调用起作业后先等一个 oneshot：等待期内完成就把结果直接作为
//! 工具结果交回（不写文件、不发通知）；等待者放弃（超时）后同一个作业
//! 继续跑，输出开始落盘，完成时走后台通知管线。交接与转后台在同一把锁里
//! 判读，不会出现「返回了后台句柄却不发通知」的竞态。

use std::sync::{Arc, Mutex};

use tokio::sync::oneshot;

use super::task::BackgroundStatus;

/// 前台等待期的完成结果。作业在等待期内完成时直接交回工具调用，
/// 不再发后台完成通知；调用方放弃等待后，后续完成仍走通知管线。
pub struct BackgroundCompletion {
    pub status: BackgroundStatus,
    pub output: String,
}

/// 作业交给调用方的句柄：任务 id 与前台等待的完成通道
pub struct BackgroundHandle {
    pub task_id: String,
    /// 前台方式起的作业才有：等待期内完成时结果从这里交回
    pub completion: Option<oneshot::Receiver<BackgroundCompletion>>,
    /// 交接状态机：前台方式起的作业才有；显式后台的作业为 None
    pub handoff: Option<Arc<BackgroundHandoff>>,
}

enum HandoffState {
    Waiting(Option<oneshot::Sender<BackgroundCompletion>>),
    Completed,
    Background,
}

pub struct BackgroundHandoff {
    state: Mutex<HandoffState>,
}

impl BackgroundHandoff {
    pub fn new(sender: oneshot::Sender<BackgroundCompletion>) -> Self {
        Self {
            state: Mutex::new(HandoffState::Waiting(Some(sender))),
        }
    }

    /// 试图把结果交回前台。只有状态仍是 Waiting 时成功；这一步与
    /// promote 互斥，避免“返回后台句柄但不发通知”的竞态。
    pub fn complete(&self, status: BackgroundStatus, output: String) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let HandoffState::Waiting(sender) = &mut *state else {
            return false;
        };
        let sent = sender
            .take()
            .map(|tx| tx.send(BackgroundCompletion { status, output }).is_ok())
            .unwrap_or(false);
        if sent {
            *state = HandoffState::Completed;
        } else {
            *state = HandoffState::Background;
        }
        sent
    }

    /// 前台放弃等待，作业转后台。Completed 表示结果已经交给前台。
    pub fn promote(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let sender = match &mut *state {
            HandoffState::Waiting(sender) => sender.take(),
            HandoffState::Completed => return true,
            HandoffState::Background => return false,
        };
        if sender.is_some() {
            *state = HandoffState::Background;
        }
        false
    }

    /// 是否已转后台（等待者放弃；从这时起输出开始落盘可读）。
    /// Completed = 结果已交回前台，不算
    pub fn is_background(&self) -> bool {
        matches!(
            &*self.state.lock().unwrap_or_else(|e| e.into_inner()),
            HandoffState::Background
        )
    }
}

/// 前台结果正文：两条流分开捕获，先 stdout 后 stderr 拼成一份——成功失败
/// 是同一份（退出码为 0 时也带着 stderr 的告警）。退出码不在这里拼：
/// 前台调用方在正文末尾统一追加一行标记，形状只由它决定
pub fn handoff_output(stdout: &str, stderr: &str) -> String {
    let mut content = stdout.to_string();
    if !stderr.is_empty() {
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        content.push_str(stderr);
    }
    content
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foreground_handoff_is_atomic() {
        let (tx, mut rx) = oneshot::channel();
        let handoff = BackgroundHandoff::new(tx);

        assert!(handoff.complete(BackgroundStatus::Done { exit: Some(0) }, "ok".to_string()),);
        assert!(handoff.promote());
        assert!(matches!(
            rx.try_recv().expect("completion should arrive"),
            BackgroundCompletion {
                status: BackgroundStatus::Done { exit: Some(0) },
                ..
            }
        ));

        let (tx, mut rx) = oneshot::channel();
        let handoff = BackgroundHandoff::new(tx);
        assert!(!handoff.promote());
        assert!(!handoff.complete(BackgroundStatus::Done { exit: Some(0) }, "ok".to_string(),));
        assert!(rx.try_recv().is_err());
    }
}
