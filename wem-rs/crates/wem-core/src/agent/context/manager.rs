//! ContextManager — 上下文管理器实体（组装 / 压缩 / 计量三合一的门面）
//!
//! 为 agent 服务的特殊实体：每次 agent 行动（turn）前的上下文由它全权处理。
//! 本文件只放实体定义与门面方法，三个职责的实现管线在兄弟模块：
//! super::pipeline（组装）、super::compact（压缩）、super::usage（计量）。
//! 设计蓝图见 docs/07-context-manager.md。

use std::sync::Arc;

use tokio::sync::Mutex;

use wem_protocol::chat_room::{AgentConfig, UserContext};
use wem_protocol::context::ContextPolicy;
use wem_protocol::message::Message;

use crate::agent::chat_room::ChatRoom;
use crate::agent::loop_runner::PersistFn;
use crate::agent::provider::{Provider, ToolDef};
use crate::agent::tools::ToolRegistry;

use super::usage::{UsageSnapshot, UsageState};
use super::{EnvironmentSnapshot, compact, pipeline};

/// 组装请求：一次 agent 行动所需的全部输入（调用方 = AgentLoop）
pub struct AssembleRequest<'a> {
    /// 房间句柄（读派生视图 + 压缩后 apply_compact 刷新）
    pub room: Arc<Mutex<ChatRoom>>,
    /// 触发消息（已追加进房间流，组装时纳入视图）
    pub user_msg: Message,
    /// 触发者的 actor 标识（"user" / agent_id；群聊 @ 过滤预留）
    pub actor: &'a str,
    /// 用户上下文（打开的文档 / IDE 集成状态；环境层的文档来源）
    pub user_context: UserContext,
    /// agent 能力（工具白名单 → tool_defs；policy 覆盖）
    pub agent_config: AgentConfig,
    /// 工具注册表（tool_defs 生成 + 预算计量）
    pub tools: Arc<ToolRegistry>,
    /// 摘要压缩用的 provider（按房间当前模型路由）
    pub provider: Arc<dyn Provider>,
    /// 模型名（压缩摘要请求用）
    pub model: String,
    /// 房间事件写入回调（boundary / 环境更新消息落流）
    pub persist: PersistFn,
}

/// 组装产物：本次行动发给 LLM 的完整上下文
pub struct AssembledContext {
    pub system: String,
    pub messages: Vec<Message>,
    pub tool_defs: Vec<ToolDef>,
    pub usage: UsageSnapshot,
}

/// 上下文管理器（per-agent 实例，由 AgentRuntime 持有；不持久化——
/// 状态从事件流派生：boundary 在流里，用量可从 usage 事件重算）
pub struct ContextManager {
    policy: ContextPolicy,
    max_context_tokens: u32,
    usage_state: UsageState,
    /// 上一轮环境快照（变化检测 → <environment-update> 注入）
    last_environment: Option<EnvironmentSnapshot>,
}

impl ContextManager {
    /// 窗口上限初始为全局默认；loop_runner 每轮组装前按当前模型声明
    /// 重设（set_window_for_model）——窗口是模型属性，不是房间属性
    pub fn new(policy: ContextPolicy) -> Self {
        Self::with_max(policy, wem_protocol::context::DEFAULT_MAX_CONTEXT_TOKENS)
    }

    pub fn with_max(policy: ContextPolicy, max_context_tokens: u32) -> Self {
        Self {
            policy,
            max_context_tokens,
            usage_state: UsageState::default(),
            last_environment: None,
        }
    }

    /// 行动前组装：预算预判（超阈值先压缩）→ 分层组装 → 计量。
    /// 永远不带超限上下文去调 LLM。见 pipeline::assemble。
    pub async fn assemble(&mut self, req: AssembleRequest<'_>) -> AssembledContext {
        pipeline::assemble(self, req).await
    }

    /// 行动中追加工具结果：更新计量（预算吃紧只标记，下轮组装时压缩）
    pub fn append_tool_result(&mut self, content_chars: usize, is_error: bool) {
        self.usage_state.add_result(content_chars, is_error);
    }

    /// 计量校准：provider 返回真实 usage 时对账（估算漂移纠正）
    pub fn calibrate(&mut self, input_tokens: u32, output_tokens: u32) {
        self.usage_state.calibrate(input_tokens, output_tokens);
    }

    /// 快照：get_context_remaining 工具 + TUI ctx% + AgentEvent::Usage 的单一来源
    pub fn snapshot(&self) -> UsageSnapshot {
        self.usage_state.snapshot(self.max_context_tokens)
    }

    pub fn policy(&self) -> &ContextPolicy {
        &self.policy
    }

    pub fn max_context_tokens(&self) -> u32 {
        self.max_context_tokens
    }

    /// 按当前模型设置窗口上限。解析规则（模型声明 > 全局默认）归上下文域——
    /// loop 只传 registry 查到的模型声明值，切模型后每轮重设、窗口跟着走
    pub fn set_window_for_model(&mut self, model_declared: Option<u32>) {
        self.max_context_tokens = model_declared
            .unwrap_or(wem_protocol::context::DEFAULT_MAX_CONTEXT_TOKENS);
    }

    /// 环境变化检测（pipeline 内部用）：对比上轮快照，变了返回（新快照, update 文本）
    pub(crate) fn diff_environment(
        &mut self,
        next: &EnvironmentSnapshot,
    ) -> Option<String> {
        let changed = self.last_environment.as_ref() != Some(next);
        if changed {
            let update = next.update_section();
            self.last_environment = Some(next.clone());
            Some(update)
        } else {
            None
        }
    }

    /// 是否已见过环境（首次 → 进 system 快照；否则走 update 通道）
    pub(crate) fn has_environment_baseline(&self) -> bool {
        self.last_environment.is_some()
    }

    /// 压缩（compact 模块入口）：追加 boundary + 刷新房间派生视图
    pub(crate) async fn compact(
        &mut self,
        room: &Arc<Mutex<ChatRoom>>,
        chat_room_id: &str,
        actor: &str,
        provider: &dyn Provider,
        model: &str,
        persist: &PersistFn,
    ) -> Result<(), String> {
        compact::compact(self, room, chat_room_id, actor, provider, model, persist).await
    }

    /// 计量全量重估（pipeline 组装末尾调用）
    pub(crate) fn usage_state_reestimate(&mut self, messages: &[Message], system: &str) {
        self.usage_state.reestimate(messages, system);
    }
}
