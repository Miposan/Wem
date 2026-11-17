//! 子 agent 的快照 — fork 的内存 clone 载体
//!
//! fork_current 克隆主 agent 成子 agent 时，把「持久状态」（身份 / 能力 /
//! 权限 / 上下文 / 用户上下文）导出成 SubAgentCheckpoint，再 from_checkpoint
//! 重建出子 runtime。休眠不走这里——休眠是销毁 runtime，状态在 agent_messages
//! 流（键 = agent_id），唤醒时从流重放。
//!
//! 序列化边界：只存持久状态；运行态（取消令牌、审批等待、幂等去重队列、
//! usage/compact 记账）一律不存——它们属于「这一轮」，不是 agent 的持久身份。
//! 执行资源也不存——RuntimeDeps 的全部字段（models / tools / context_limits /
//! execution / hooks / stats / event_tx / persist_fn / input_persist_fn /
//! history）fork 时从主 agent clone 传入。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use wem_protocol::context::ContextPolicy;
use wem_protocol::message::Message;
use wem_protocol::session::{AgentConfig, AgentKind, UserContext};

use super::agent::{AgentRuntime, RuntimeDeps};
use crate::agent::context::{ContextManager, effective_context_budget};
use crate::agent::permission::PermissionEngine;

/// 子 agent 的持久状态快照（fork 克隆的载荷）。kind 不存：快照只服务
/// fork，恢复侧恒为 Sub
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubAgentCheckpoint {
    pub id: String,
    /// fork 出生的子 agent 恒以主 agent 为 parent。导出侧（主 agent 自身
    /// parent = None）无值可搬，fork 落新身份时统一覆写（见 fork_current）
    pub parent: String,
    pub config: AgentConfig,
    pub permission: PermissionEngine,
    pub context: Vec<Message>,
    pub policy: ContextPolicy,
    pub user_context: UserContext,
}

impl AgentRuntime {
    /// 导出快照（fork 克隆用）。两把锁各自短持、不嵌套：permission 若正被
    /// 工具批的权限排程长持，嵌套等待会把所有上下文组装一起卡住
    pub async fn checkpoint(&self) -> SubAgentCheckpoint {
        let permission = self.permission.lock().await.clone();
        let cm = self.context_manager.lock().await;
        SubAgentCheckpoint {
            id: self.id.clone(),
            // 主 agent 的 parent 恒 None，这里无值可导；id/parent 都是
            // fork 落新身份时覆写的字段，占位即可
            parent: String::new(),
            config: self.config.clone(),
            permission,
            context: cm.checkpoint_messages(),
            policy: cm.policy().clone(),
            user_context: cm.user_context().clone(),
        }
    }

    /// 从快照恢复 runtime（fork：克隆持久身份与上下文，执行资源从主 agent 传）。
    /// 按字段直构（from_parts），不走 new_sub 的默认构造再拆换
    pub(crate) fn from_checkpoint(
        cp: SubAgentCheckpoint,
        session_cancel: tokio_util::sync::CancellationToken,
        deps: RuntimeDeps,
    ) -> Self {
        let model_window = deps
            .models
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .resolve_window(&cp.config.model)
            .1;
        let context_budget = {
            let limits = deps
                .context_limits
                .read()
                .unwrap_or_else(|e| e.into_inner());
            effective_context_budget(AgentKind::Sub, model_window, &limits)
        };
        let mut cm = ContextManager::with_max(cp.policy, context_budget);
        cm.set_messages(cp.context);
        cm.set_user_context(cp.user_context);
        AgentRuntime::from_parts(
            AgentKind::Sub,
            cp.id,
            // fork 出生的 parent 恒有值（fork_current 已覆写成 MAIN_ACTOR）
            Some(cp.parent),
            cp.config,
            Arc::new(Mutex::new(cp.permission)),
            Arc::new(Mutex::new(cm)),
            session_cancel,
            deps,
        )
    }
}
