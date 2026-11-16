//! 子 agent 的快照 — fork 的内存 clone 载体
//!
//! fork_current 克隆主 agent 成子 agent 时，把「持久状态」（身份 / 能力 /
//! 权限 / 上下文 / 用户上下文）导出成 SubAgentCheckpoint，再 from_checkpoint
//! 重建出子 runtime。休眠不走这里——休眠是销毁 runtime，状态在 session_events
//! 流（session_id = agent_id），唤醒时从流重放。
//!
//! 序列化边界：只存持久状态；运行态（取消令牌、审批等待、幂等去重队列、
//! usage/compact 记账）一律不存——它们属于「这一轮」，不是 agent 的持久身份。
//! 执行资源（registry/tools/hooks/stats/event_tx/persist_fn/control）也不存——
//! fork 时从主 agent 的 RuntimeDeps clone 传入。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use wem_protocol::context::ContextPolicy;
use wem_protocol::message::Message;
use wem_protocol::session::{AgentConfig, AgentKind, UserContext};

use super::agent::{AgentRuntime, RuntimeDeps};
use crate::agent::context::{ContextManager, effective_context_budget};
use crate::agent::permission::PermissionEngine;

/// 子 agent 的持久状态快照（fork 克隆的载荷）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubAgentCheckpoint {
    pub id: String,
    pub kind: AgentKind,
    pub parent: Option<String>,
    pub config: AgentConfig,
    pub permission: PermissionEngine,
    pub context: Vec<Message>,
    pub policy: ContextPolicy,
    pub user_context: UserContext,
}

impl AgentRuntime {
    /// 导出快照（fork 克隆用）
    pub async fn checkpoint(&self) -> SubAgentCheckpoint {
        let cm = self.context_manager.lock().await;
        let permission = self.permission.lock().await;
        SubAgentCheckpoint {
            id: self.id.clone(),
            kind: self.kind,
            parent: self.parent.clone(),
            config: self.config.clone(),
            permission: permission.clone(),
            context: cm.checkpoint_messages(),
            policy: cm.policy().clone(),
            user_context: cm.user_context().clone(),
        }
    }

    /// 从快照恢复 runtime（fork：克隆持久身份与上下文，执行资源从主 agent 传）
    pub fn from_checkpoint(
        cp: SubAgentCheckpoint,
        session_cancel: tokio_util::sync::CancellationToken,
        deps: RuntimeDeps,
    ) -> Self {
        let policy = cp.policy.clone();
        let model = if cp.config.model.is_empty() {
            deps.models
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .default_model()
                .to_string()
        } else {
            cp.config.model.clone()
        };
        let model_window = deps
            .models
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .context_budget(&model);
        let context_budget = {
            let limits = deps
                .context_limits
                .read()
                .unwrap_or_else(|e| e.into_inner());
            effective_context_budget(AgentKind::Sub, model_window, &limits)
        };
        let mut rt = AgentRuntime::new_sub(
            cp.id,
            cp.parent.unwrap_or_else(|| "main".to_string()),
            cp.config.clone(),
            &policy,
            Vec::new(),
            session_cancel,
            deps,
        );
        let mut cm = ContextManager::with_max(policy, context_budget);
        cm.set_messages(cp.context);
        cm.set_user_context(cp.user_context);
        rt.context_manager = Arc::new(Mutex::new(cm));
        rt.permission = Arc::new(Mutex::new(cp.permission));
        rt
    }
}
