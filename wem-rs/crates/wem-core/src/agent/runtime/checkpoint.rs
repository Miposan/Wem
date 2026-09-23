//! 子 agent 的快照 — fork 的内存 clone 载体
//!
//! fork_current 克隆主 agent 成子 agent 时，把「持久状态」（身份 / 能力 /
//! 权限 / 上下文 / 用户上下文）导出成 SubAgentCheckpoint，再 from_checkpoint
//! 重建出子 runtime。休眠不走这里——休眠是销毁 runtime，状态在 session_events
//! 流（session_id = agent_id），唤醒时从流重放。
//!
//! 序列化边界：只存持久状态；运行态（取消令牌、审批等待、幂等去重队列、
//! usage/compact 记账）一律不存——它们属于「这一轮」，不是 agent 的持久身份。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use wem_protocol::context::{ContextPolicy, ViewedMessage};
use wem_protocol::session::{AgentConfig, UserContext};

use super::agent::{AgentKind, AgentRuntime};
use crate::agent::context::ContextManager;
use crate::agent::permission::PermissionEngine;

/// 子 agent 的持久状态快照（休眠落盘 / fork 克隆的载荷）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubAgentCheckpoint {
    pub id: String,
    pub kind: AgentKind,
    pub parent: Option<String>,
    pub session_id: String,
    pub config: AgentConfig,
    pub permission: PermissionEngine,
    pub context: Vec<ViewedMessage>,
    pub policy: ContextPolicy,
    pub user_context: UserContext,
}

impl AgentRuntime {
    /// 导出快照（休眠落盘 / fork 克隆共用）
    pub async fn checkpoint(&self) -> SubAgentCheckpoint {
        let cm = self.context_manager.lock().await;
        let permission = self.permission.lock().await;
        SubAgentCheckpoint {
            id: self.id.clone(),
            kind: self.kind,
            parent: self.parent.clone(),
            session_id: self.session_id.clone(),
            config: self.config.clone(),
            permission: permission.clone(),
            context: cm.context().to_vec(),
            policy: cm.policy().clone(),
            user_context: self.user_context.clone(),
        }
    }

    /// 从快照恢复 runtime（唤醒：Hibernated → Idle，保留持久身份与上下文）
    pub fn from_checkpoint(
        cp: SubAgentCheckpoint,
        session_cancel: tokio_util::sync::CancellationToken,
    ) -> Self {
        // 先 clone 出构造 new() 所需的借用，再 move 其余字段
        let policy = cp.policy.clone();
        let config = cp.config.clone();
        let session_id = cp.session_id.clone();
        let mut rt = AgentRuntime::new(session_id, config, &policy, Vec::new(), session_cancel);
        rt.id = cp.id;
        rt.kind = cp.kind;
        rt.parent = cp.parent;
        let mut cm = ContextManager::new(cp.policy);
        cm.set_context(cp.context);
        rt.context_manager = Arc::new(Mutex::new(cm));
        rt.permission = Arc::new(Mutex::new(cp.permission));
        rt.user_context = cp.user_context;
        rt
    }
}
