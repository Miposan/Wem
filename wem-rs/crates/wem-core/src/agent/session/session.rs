//! Session — 纯对话历史（数据，持久化在 SQLite）
//!
//! Session 只存历史记录和元数据，不持有任何运行时状态。
//! 运行时状态（权限、审批、取消令牌等）在 AgentRuntime 里。
//! 一个 Session 可以被不同的 AgentRuntime 反复读取——换模型/换工具不改 Session。

use crate::agent::provider::Message;

/// 对话历史（纯数据）
///
/// 生命周期：用户说第一句话时创建，后续每轮追加消息，压缩时被改写。
/// 不持有 model/tools/permission —— 那些是 agent 的事。
pub struct Session {
    pub id: String,
    /// 工作空间路径（None = 全局 session；Some = 项目级）
    pub workspace: Option<std::path::PathBuf>,
    /// 父 session ID（None = 顶层；Some = 子 agent 创建的 session）
    pub parent_session_id: Option<String>,
    /// 对话消息历史
    pub messages: Vec<Message>,
    /// 会话标题（从首条用户消息派生）
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
}

impl Session {
    pub fn new(id: String, workspace: Option<std::path::PathBuf>) -> Self {
        let now = crate::util::now_iso();
        Self {
            id,
            workspace,
            parent_session_id: None,
            messages: Vec::new(),
            title: String::new(),
            created_at: now.clone(),
            updated_at: now,
        }
    }

    pub fn push_message(&mut self, msg: Message) {
        self.messages.push(msg);
    }
}
