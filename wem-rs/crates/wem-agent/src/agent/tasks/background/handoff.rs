//! 前台交接 — 结果交回前台还是转后台，只在这里判一次
//!
//! 前台工具调用起命令后先等一个 oneshot：等待期内完成就把结果直接作为
//! 工具结果交回（不写文件、不发通知）；等待者放弃（超时）后同一个任务
//! 继续跑，输出开始落盘，完成时走后台通知管线。交接与转后台在同一把锁里
//! 判读，不会出现「返回了后台句柄却不发通知」的竞态。

use std::sync::{Arc, Mutex};

use tokio::sync::oneshot;

use crate::agent::tasks::TaskStatus;

/// 前台等待期的完成结果。任务在等待期内完成时直接交回工具调用，
/// 不再发后台完成通知；调用方放弃等待后，后续完成仍走通知管线。
pub struct ForegroundCompletion {
    pub status: TaskStatus,
    pub output: String,
}

/// 前台命令的任务句柄与完成通道
pub struct ForegroundTask {
    pub task_id: String,
    pub completion: oneshot::Receiver<ForegroundCompletion>,
    pub(super) command: String,
    pub(super) summary: Option<String>,
    pub(super) agent_id: String,
    pub(super) started_at: String,
    pub(super) handoff: Arc<ForegroundHandoff>,
}

enum HandoffState {
    Waiting(Option<oneshot::Sender<ForegroundCompletion>>),
    Completed,
    Background,
}

pub(super) struct ForegroundHandoff {
    state: Mutex<HandoffState>,
}

impl ForegroundHandoff {
    pub(super) fn new(sender: oneshot::Sender<ForegroundCompletion>) -> Self {
        Self {
            state: Mutex::new(HandoffState::Waiting(Some(sender))),
        }
    }

    /// 试图把结果交回前台。只有状态仍是 Waiting 时成功；这一步与
    /// promote_to_background 互斥，避免“返回后台句柄但不发通知”的竞态。
    pub(super) fn complete(&self, status: TaskStatus, output: String) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let HandoffState::Waiting(sender) = &mut *state else {
            return false;
        };
        let sent = sender
            .take()
            .map(|tx| tx.send(ForegroundCompletion { status, output }).is_ok())
            .unwrap_or(false);
        if sent {
            *state = HandoffState::Completed;
        } else {
            *state = HandoffState::Background;
        }
        sent
    }

    /// 前台放弃等待，任务转后台。Completed 表示结果已经交给前台。
    pub(super) fn promote(&self) -> bool {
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
    pub(super) fn is_background(&self) -> bool {
        matches!(
            &*self.state.lock().unwrap_or_else(|e| e.into_inner()),
            HandoffState::Background
        )
    }
}

/// 前台结果正文：两条流分开捕获，先 stdout 后 stderr 拼成一份——成功失败
/// 是同一份（退出码为 0 时也带着 stderr 的告警）。退出码不在这里拼：
/// 前台调用方在正文末尾统一追加一行标记，形状只由它决定
pub(super) fn foreground_output(stdout: &str, stderr: &str) -> String {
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
        let handoff = ForegroundHandoff::new(tx);

        assert!(handoff.complete(TaskStatus::Done { exit: Some(0) }, "ok".to_string(),));
        assert!(handoff.promote());
        assert!(matches!(
            rx.try_recv().expect("completion should arrive"),
            ForegroundCompletion {
                status: TaskStatus::Done { exit: Some(0) },
                ..
            }
        ));

        let (tx, mut rx) = oneshot::channel();
        let handoff = ForegroundHandoff::new(tx);
        assert!(!handoff.promote());
        assert!(!handoff.complete(TaskStatus::Done { exit: Some(0) }, "ok".to_string(),));
        assert!(rx.try_recv().is_err());
    }
}
