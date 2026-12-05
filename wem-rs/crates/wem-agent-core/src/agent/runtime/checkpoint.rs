//! 子 agent 的快照 — fork 的内存 clone 载体
//!
//! 复制 agent（fork）克隆主 agent 成子 agent 时，把「持久状态」（身份 / 能力 /
//! 上下文 / 用户上下文）导出成 SubAgentCheckpoint，再 from_checkpoint
//! 重建出子 runtime。休眠不走这里——休眠是销毁 runtime，状态在 agent_messages
//! 流（键 = agent_id），唤醒时从流重放。
//!
//! 权限引擎不在快照里：它是会话里唯一的一份，主 agent 持有、子 agent 共用
//!（同一份引擎，审批沉淀的 AllowAlways / DenyAlways 两边同时看得见）。装进
//! 快照就变成了「克隆副本」，恢复完还得靠事后赋值把副本换掉；恢复入口因此
//! 把引擎作为必传参数，「克隆」与「共享」在同一处说清。
//!
//! 序列化边界：只存持久状态；运行态（取消令牌、审批等待、幂等去重队列、
//! usage/compact 记账）一律不存——它们属于「这一轮」，不是 agent 的持久身份。
//! 执行资源也不存——RuntimeDeps 的全部字段（models / tools / context_limits /
//! execution / hooks / stats / sink / persist_fn / input_persist_fn /
//! history）fork 时从主 agent clone 传入。

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::agent::context::ContextPolicy;
use crate::agent::context::UserContext;
use crate::agent::ledger::LedgerMessage;
use crate::agent::runtime::AgentKind;
use crate::agent::runtime::config::AgentConfig;

use super::agent::{AgentRuntime, RuntimeDeps};
use crate::agent::context::{ContextManager, effective_context_budget};
use crate::agent::permission::PermissionEngine;

/// 子 agent 的持久状态快照（fork 克隆的载荷）。kind 不存：快照只服务
/// fork，恢复侧恒为 Sub
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubAgentCheckpoint {
    pub id: String,
    /// fork 出生的子 agent 恒以主 agent 为 parent。导出侧（主 agent 自身
    /// parent = None）无值可搬，fork 落新身份时统一覆写（见复制 agent 的造人路径）
    pub parent: String,
    pub config: AgentConfig,
    pub context: Vec<LedgerMessage>,
    pub policy: ContextPolicy,
    pub user_context: UserContext,
}

impl AgentRuntime {
    /// 导出快照（fork 克隆用）。只碰上下文一把锁：权限引擎不参与克隆，
    /// 恢复时由调用方交出主 agent 那一个实例
    pub async fn checkpoint(&self) -> SubAgentCheckpoint {
        let cm = self.context_manager.lock().await;
        SubAgentCheckpoint {
            id: self.id.clone(),
            // 主 agent 的 parent 恒 None，这里无值可导；id/parent 都是
            // fork 落新身份时覆写的字段，占位即可
            parent: String::new(),
            config: self.config.clone(),
            context: cm.checkpoint_messages(),
            policy: cm.policy().clone(),
            user_context: cm.user_context().clone(),
        }
    }

    /// 从快照恢复 runtime（fork：克隆持久身份与上下文，执行资源与权限引擎从
    /// 主 agent 传）。按字段直构（from_parts），不走 new_sub 的默认构造再拆换。
    ///
    /// permission 是必传参数而不是快照字段：主 / 子共享同一个引擎实例这件事，
    /// 只能在构造处表达。先造副本、再由调用方事后覆盖回主 agent 的那一份，
    /// 中间就存在一个没人共享的引擎，而「两条出生路径权限语义一致」只能靠
    /// 注释去提醒
    pub fn from_checkpoint(
        cp: SubAgentCheckpoint,
        permission: Arc<Mutex<PermissionEngine>>,
        scope_cancel: tokio_util::sync::CancellationToken,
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
        let mut cm = ContextManager::with_max(
            cp.policy,
            context_budget,
            deps.prompt.clone(),
            deps.probe.clone(),
        );
        cm.set_messages(cp.context);
        cm.set_user_context(cp.user_context);
        AgentRuntime::from_parts(
            AgentKind::Sub,
            cp.id,
            Some(cp.parent),
            cp.config,
            permission,
            Arc::new(Mutex::new(cm)),
            scope_cancel,
            deps,
        )
    }
}
