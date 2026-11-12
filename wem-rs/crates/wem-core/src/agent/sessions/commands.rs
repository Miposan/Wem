//! SessionCommandService — RPC/直连命令的统一装载边界。
//!
//! 会话命令需要“按需装载后执行”的公共策略；目录只负责查找，命令层负责
//! 装载和返回稳定的 NotFound/错误。

use std::sync::Arc;

use super::{Session, SessionManager};

pub struct SessionCommandService<'a> {
    manager: &'a SessionManager,
}

impl<'a> SessionCommandService<'a> {
    pub fn new(manager: &'a SessionManager) -> Self {
        Self { manager }
    }

    pub async fn load(&self, session_id: &str) -> Option<Arc<Session>> {
        self.manager.load_session(session_id).await;
        self.manager.get_session(session_id)
    }
}
