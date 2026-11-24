//! SessionCommandService — RPC/直连命令的统一装载边界。
//!
//! 会话命令需要“按需装载后执行”的公共策略；目录只负责查找，命令层负责
//! 装载和返回稳定的 NotFound/错误。

use std::sync::Arc;

use super::manager::SessionManager;
use super::session::Session;

pub struct SessionCommandService<'a> {
    manager: &'a SessionManager,
}

impl<'a> SessionCommandService<'a> {
    pub fn new(manager: &'a SessionManager) -> Self {
        Self { manager }
    }

    /// 用户命令的装载边界：不在内存就按需装载（DB 有即可），再执行。
    /// 「这条命令要不要透明装载」是命令自己的属性——由它调 load 还是
    /// live 表达，不再散落成三种手写组合
    pub async fn load(&self, session_id: &str) -> Option<Arc<Session>> {
        self.manager.load_session(session_id).await;
        self.manager.get_session(session_id)
    }

    /// 只对活着的执行现场有意义的命令（中止 / 应答审批与提问 / 取消子
    /// agent / 更新用户上下文）：会话未装载时没有可作用的现场，不装载、
    /// 直接报未找到——装载一份空 runtime 去「中止」反而掩盖调用错误
    pub fn live(&self, session_id: &str) -> Option<Arc<Session>> {
        self.manager.get_session(session_id)
    }
}
