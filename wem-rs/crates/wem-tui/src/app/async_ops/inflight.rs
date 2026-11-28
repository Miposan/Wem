//! UI 侧在途请求的管理：请求编号、会话代次、去重与取消。

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::command::{
    BackendCommand, CommandEnvelope, CommandOutcome, CommandResult, RequestKey, RequestPolicy,
};

use crate::app::App;

/// UI 侧异步请求状态：请求编号、代次、去重与 outbox。
pub(crate) struct AsyncState {
    next_request_id: u64,
    session_generation: Arc<AtomicU64>,
    cancel_epoch: Arc<AtomicU64>,
    in_flight: HashMap<RequestKey, u64>,
    latest: HashMap<RequestKey, u64>,
    pub(super) outbox: Vec<CommandEnvelope>,
    /// 用户最后点开的会话（LoadSession 的目标）。加载结果按它判归属，
    /// 不走会话代次——代次是「旧会话的界面事实」，而进入会话是用户在
    /// 页面上点出来的新意图，不该被上一次切换的收尾作废
    pub(crate) pending_load: Option<String>,
}

impl Default for AsyncState {
    fn default() -> Self {
        Self {
            next_request_id: 0,
            session_generation: Arc::new(AtomicU64::new(0)),
            cancel_epoch: Arc::new(AtomicU64::new(0)),
            in_flight: HashMap::new(),
            latest: HashMap::new(),
            outbox: Vec::new(),
            pending_load: None,
        }
    }
}

impl AsyncState {
    pub(super) fn enqueue(&mut self, command: BackendCommand) -> bool {
        let key = command.request_key();
        let policy = command.policy();
        let cancel_sensitive = command.cancel_sensitive();
        if policy == RequestPolicy::SingleFlight
            && key
                .as_ref()
                .is_some_and(|key| self.in_flight.contains_key(key))
        {
            return false;
        }
        self.next_request_id = self.next_request_id.saturating_add(1);
        let request_id = self.next_request_id;
        if let Some(key) = &key {
            self.in_flight.insert(key.clone(), request_id);
            if policy == RequestPolicy::Latest {
                self.latest.insert(key.clone(), request_id);
            }
        }
        self.outbox.push(CommandEnvelope {
            request_id,
            session_generation: self.session_generation.load(Ordering::Acquire),
            cancel_epoch: self.cancel_epoch.load(Ordering::Acquire),
            cancel_sensitive,
            key,
            command,
        });
        true
    }

    pub(super) fn finish(&mut self, result: &CommandResult) -> bool {
        if let Some(key) = &result.key
            && self.in_flight.get(key) == Some(&result.request_id)
        {
            self.in_flight.remove(key);
        }
        // 会话加载：按「用户最后点开的会话」判归属，不走会话代次；同一会话
        // 的多次加载仍按 Latest 去重（旧请求的迟到结果不覆盖新结果）。进入
        // 会话的结果若被代次吞掉，界面停在启动页/欢迎卡上，看起来像「没记录」
        if let CommandOutcome::SessionLoaded { session_id, .. } = &result.outcome {
            if self.pending_load.as_deref() != Some(session_id.as_str()) {
                return false;
            }
            if let Some(key) = &result.key
                && self
                    .latest
                    .get(key)
                    .is_some_and(|latest| *latest != result.request_id)
            {
                return false;
            }
            return true;
        }
        if result.session_generation != self.session_generation.load(Ordering::Acquire) {
            return false;
        }
        if let Some(key) = &result.key
            && self
                .latest
                .get(key)
                .is_some_and(|latest| *latest != result.request_id)
        {
            return false;
        }
        true
    }

    /// 撤取消费回合：令尚未执行的发送 / 审批 / 问答命令失效。
    fn begin_cancel(&mut self, session_id: &str) {
        self.cancel_epoch.fetch_add(1, Ordering::AcqRel);
        self.in_flight.retain(|key, _| {
            !matches!(
                key,
                RequestKey::Permission(id, _) if id == session_id
            )
        });
        self.in_flight
            .remove(&RequestKey::Question(session_id.to_string()));
    }

    /// 会话切换 / 返回启动页：立刻作废旧代次、未提交的命令和去重表。
    pub(super) fn invalidate_session(&mut self) {
        self.session_generation.fetch_add(1, Ordering::AcqRel);
        self.in_flight.clear();
        self.latest.clear();
        // 会话加载是用户点出来的导航意图，不是旧会话的残留命令：保留它，
        // 否则「切换收尾」与「用户点了下一个会话」同帧时，那一下被静默吞掉
        self.outbox
            .retain(|envelope| matches!(envelope.command, BackendCommand::LoadSession { .. }));
    }
}

impl App {
    /// UI 线程提交命令；单飞类请求被在途同类请求挡住时返回 false。
    pub(crate) fn request_backend(&mut self, command: BackendCommand) -> bool {
        self.async_state.enqueue(command)
    }

    pub(crate) fn drain_backend_commands(&mut self) -> Vec<CommandEnvelope> {
        std::mem::take(&mut self.async_state.outbox)
    }

    /// 离开 / 切换会话时统一作废旧代次，避免旧 RPC 晚到覆盖新视图。
    pub(crate) fn invalidate_session_requests(&mut self) {
        self.async_state.invalidate_session();
        // 回启动页 = 用户放弃「进入某会话」的意图：迟到的加载结果不再把人拽回去
        self.async_state.pending_load = None;
    }

    pub(crate) fn session_generation_handle(&self) -> Arc<AtomicU64> {
        self.async_state.session_generation.clone()
    }

    pub(crate) fn cancel_epoch_handle(&self) -> Arc<AtomicU64> {
        self.async_state.cancel_epoch.clone()
    }

    pub(crate) fn begin_cancel_epoch(&mut self) {
        let session_id = self.agent.session_id.clone();
        self.async_state.begin_cancel(&session_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wem_protocol::wire::agent::event::QuestionReply;

    #[test]
    fn single_flight_result_is_not_rejected_by_latest_tracking() {
        let mut state = AsyncState::default();
        assert!(state.enqueue(BackendCommand::Question {
            session_id: "s1".into(),
            reply: QuestionReply::default(),
        }));
        let envelope = state.outbox.pop().expect("question command");
        let result = CommandResult {
            request_id: envelope.request_id,
            session_generation: envelope.session_generation,
            key: envelope.key,
            outcome: CommandOutcome::QuestionResolved {
                label: "answered".into(),
                result: Ok(()),
            },
        };

        assert!(state.finish(&result));
        assert!(state.in_flight.is_empty());
    }

    #[test]
    fn latest_policy_rejects_an_older_result() {
        let mut state = AsyncState::default();
        assert!(state.enqueue(BackendCommand::LoadSession {
            session_id: "s1".into(),
        }));
        let old = state.outbox.pop().expect("old load");
        assert!(state.enqueue(BackendCommand::LoadSession {
            session_id: "s2".into(),
        }));
        let new = state.outbox.pop().expect("new load");
        // 模拟 request_resume_session：最后点开的是 s2
        state.pending_load = Some("s2".into());
        let result = |envelope: CommandEnvelope, session_id: &str| CommandResult {
            request_id: envelope.request_id,
            session_generation: envelope.session_generation,
            key: envelope.key,
            outcome: CommandOutcome::SessionLoaded {
                session_id: session_id.into(),
                result: Err(crate::daemon_api::SessionLoadError::Failed(
                    "not used".into(),
                )),
            },
        };

        assert!(!state.finish(&result(old, "s1")), "旧会话的迟到结果不落地");
        assert!(state.finish(&result(new, "s2")));
    }

    /// 进入会话的结果不被会话代次吞掉：代次是旧会话的界面事实，进入是用户
    /// 新点出来的意图。此前切换收尾的 invalidate 会把它静默丢弃，界面停在
    /// 启动页/欢迎卡上——「明明有记录却像空的」
    #[test]
    fn load_result_survives_session_generation_bump() {
        let mut state = AsyncState {
            pending_load: Some("s2".into()),
            ..AsyncState::default()
        };
        assert!(state.enqueue(BackendCommand::LoadSession {
            session_id: "s2".into(),
        }));
        let envelope = state.outbox.pop().expect("load enqueued");
        // 上一会话的切换收尾：推进代次（不给用户点的那一下作废）
        state.invalidate_session();
        let result = CommandResult {
            request_id: envelope.request_id,
            session_generation: envelope.session_generation,
            key: envelope.key,
            outcome: CommandOutcome::SessionLoaded {
                session_id: "s2".into(),
                result: Err(crate::daemon_api::SessionLoadError::Failed(
                    "not used".into(),
                )),
            },
        };
        assert!(
            state.finish(&result),
            "加载结果应按 pending_load 落地，不因代次过期被丢"
        );
    }

    /// 回启动页 = 放弃进入：迟到的加载结果不再落地，不把人拽回会话
    #[test]
    fn load_result_dropped_after_returning_to_landing() {
        let mut state = AsyncState::default();
        assert!(state.enqueue(BackendCommand::LoadSession {
            session_id: "s2".into(),
        }));
        let envelope = state.outbox.pop().expect("load enqueued");
        state.pending_load = Some("s2".into());
        state.pending_load = None; // invalidate_session_requests
        let result = CommandResult {
            request_id: envelope.request_id,
            session_generation: envelope.session_generation,
            key: envelope.key,
            outcome: CommandOutcome::SessionLoaded {
                session_id: "s2".into(),
                result: Err(crate::daemon_api::SessionLoadError::Failed(
                    "not used".into(),
                )),
            },
        };
        assert!(!state.finish(&result), "离开后迟到的结果不落地");
    }

    /// invalidate 清掉旧会话残留命令，但保留用户刚点开的 LoadSession
    #[test]
    fn invalidate_keeps_pending_load_command() {
        let mut state = AsyncState::default();
        assert!(state.enqueue(BackendCommand::LoadSession {
            session_id: "s2".into(),
        }));
        assert!(state.enqueue(BackendCommand::Stats));
        state.invalidate_session();
        assert_eq!(state.outbox.len(), 1, "只保留加载命令");
        assert!(matches!(
            state.outbox[0].command,
            BackendCommand::LoadSession { .. }
        ));
    }
}
