//! ContextManager — 上下文管理器实体（组装 / 压缩 / 计量三合一的门面）
//!
//! 为 agent 服务的特殊实体：每次 agent 行动（loop）前的上下文由它全权处理。
//! 本文件只放实体定义与门面方法，三个职责的实现管线在兄弟模块：
//! super::pipeline（组装）、super::compact（压缩）、super::usage（计量）。
//! 设计蓝图见 docs/07-context-manager.md。

use std::sync::Arc;


use wem_protocol::session::{AgentConfig, MessageSource, UserContext};
use wem_protocol::context::{CompactStatus, ContextPolicy, ViewedMessage};
use wem_protocol::message::Message;

use crate::agent::runtime::loop_runner::PersistFn;
use crate::agent::provider::{Provider, ToolDef};
use crate::agent::tools::ToolRegistry;

use super::usage::{UsageSnapshot, UsageState};
use super::compact::{self, CompactOutcome};
use super::{EnvironmentSnapshot, pipeline};

/// 组装请求：一次 agent 行动所需的全部输入（调用方 = AgentLoop）
pub struct AssembleRequest {
    /// 用户上下文（打开的文档 / IDE 集成状态；环境层的文档来源）
    pub user_context: UserContext,
    /// agent 能力（工具白名单 → tool_defs；policy 覆盖）
    pub agent_config: AgentConfig,
    /// 工具注册表（tool_defs 生成 + 预算计量）
    pub tools: Arc<ToolRegistry>,
    /// 摘要压缩用的 provider（按会话当前模型路由）。None = 模型未注册：
    /// 跳过压缩，其余照常组装——上下文组装本身不依赖 provider
    pub provider: Option<Arc<dyn Provider>>,
    /// 模型名（压缩摘要请求用）
    pub model: String,
    /// 会话事件写入回调（boundary 落流走账本唯一写路径）
    pub persist: PersistFn,
}

/// 组装产物：本次行动发给 LLM 的上下文。只装给模型的东西（system /
/// messages / tool_defs）——计量快照与压缩警告位不在这里：前者按需从
/// snapshot() 取，后者由 take_compact_stalled() 取走。
/// Clone：容灾切备选模型时复用同一份组装产物（不重新组装）
#[derive(Clone)]
pub struct AssembledContext {
    pub system: String,
    pub messages: Vec<Message>,
    pub tool_defs: Vec<ToolDef>,
}

/// 后台压缩的状态（v2：后台预备 + step 边界替换；全部内存态，不持久化——
/// boundary 落流才是持久事实，这里只管「跑没跑、有没有就绪结果」）
#[derive(Default)]
pub(crate) struct CompactState {
    /// 后台摘要任务进行中（触发去重：进行中不再起第二个）
    in_flight: bool,
    /// 待应用：摘要完成，等下一个 assemble 开头（step 边界）消费。
    /// 摘要结果不能在完成时刻直接落流——配对不变量要求 boundary 只落在
    /// tool_use↔tool_result 配对完整边界，step 开始处天然安全
    pending: Option<CompactOutcome>,
    /// 连续压不动计数：应用压缩后用量仍超 soft 线则 +1，低于则清零；
    /// 达到 compact_max_retries 后不再自动触发（警告已发，需换大窗口模型）
    no_progress: usize,
    /// 压不动警告待发（达上限时置位，loop 组装后取走广播一次）
    stalled: bool,
}

/// 上下文管理器（per-agent 实例，由 AgentRuntime 持有）——内存上下文的
/// 拥有者：治理者拥有治理对象。context 是带来源的消息投影（流经折叠规则的
/// 派生物，非权威——真相在 session 事件流，恢复时重放重建喂回这里）；
/// 注入区（环境/hook）在组装时现场合成，不落流
pub struct ContextManager {
    policy: ContextPolicy,
    max_context_tokens: u32,
    usage_state: UsageState,
    compact_state: CompactState,
    /// 忙时到达的通知排队处（02 第七章）：此刻上下文尾部可能有未闭合的
    /// tool_use，直接 append 会把消息插进 tool_use 与 tool_result 之间，
    /// 破坏配对相邻性。下一次组装（step 边界，配对完整）开头排干
    pending_notices: Vec<ViewedMessage>,
    /// 内存上下文：带来源的消息列表（治理对象——追加 / 折叠 / 截断 / 分账
    /// 都作用于它；组装出口投影剥掉来源，Vec<Message> 给模型）
    context: Vec<ViewedMessage>,
    /// 上一轮环境快照（变化检测 → <environment-update> 注入）
    last_environment: Option<EnvironmentSnapshot>,
    /// 用户上下文（打开的文档 / IDE 集成；环境层的来源。归这里不归
    /// AgentRuntime——它是环境信息，与组装同域）
    user_context: wem_protocol::session::UserContext,
    /// 项目说明书（AGENTS.md 系列）缓存：会话首个 step 加载一次，
    /// 之后组装热路径不再做文件 IO（说明书在会话期视作稳定）
    project_doc: Option<String>,
}

/// 环境快照比对结果（ContextManager::observe_environment 的返回值）
pub(crate) enum EnvironmentDelta {
    /// 首次见到环境：调用方把快照段拼进 system 尾部
    First,
    /// 环境变了：调用方把 update 文本注入消息流（不落账本）
    Changed(String),
    /// 没变：什么都不做
    Unchanged,
}

impl ContextManager {
    /// 窗口上限初始为全局默认；loop_runner 每轮组装前按当前模型声明
    /// 重设（set_window_for_model）——窗口是模型属性，不是会话属性
    pub fn new(policy: ContextPolicy) -> Self {
        Self::with_max(policy, wem_protocol::context::DEFAULT_MAX_CONTEXT_TOKENS)
    }

    pub fn with_max(policy: ContextPolicy, max_context_tokens: u32) -> Self {
        Self {
            policy,
            max_context_tokens,
            usage_state: UsageState::default(),
            compact_state: CompactState::default(),
            pending_notices: Vec::new(),
            context: Vec::new(),
            last_environment: None,
            user_context: wem_protocol::session::UserContext::default(),
            project_doc: None,
        }
    }

    /// 项目说明书（首个 step 加载一次并缓存；无文件时为空串）。
    /// pipeline 组装时调用，注入 system 静态段尾部
    pub(crate) async fn project_doc(&mut self, working_dir: &std::path::Path) -> &str {
        if self.project_doc.is_none() {
            self.project_doc = Some(super::project_doc::load(working_dir).await);
        }
        self.project_doc.as_deref().unwrap_or("")
    }

    /// 用户上下文（loop 组装读；环境层来源）
    pub(crate) fn user_context(&self) -> &wem_protocol::session::UserContext {
        &self.user_context
    }

    /// 更新用户上下文（update_context RPC 写这里）
    pub(crate) fn set_user_context(&mut self, ctx: wem_protocol::session::UserContext) {
        self.user_context = ctx;
    }

    // ─── 内存上下文的维护（产生点一个动作两步：persist 账本 + 这里 append）──

    /// 追加一条消息（用户输入 / 工具结果 / 助手回复）。
    /// 落流由调用方经 persist 完成（账本唯一写路径），本方法只动内存上下文
    pub(crate) fn append_message(&mut self, message: Message, source: Option<MessageSource>) {
        self.context.push(ViewedMessage::new(message, source));
    }

    /// 忙时通知入队（02 第七章）：此刻上下文尾部可能有未闭合的 tool_use，
    /// 直接 append 会插进 tool_use 与 tool_result 之间破坏配对相邻性——
    /// 排队，下一次组装（配对完整边界）开头排干。落流照旧由调用方先完成
    pub(crate) fn push_pending_notice(&mut self, message: Message) {
        self.pending_notices.push(ViewedMessage::new(message, Some(MessageSource::Notice)));
    }

    /// 组装开头排干待注入通知（pipeline 调用，一次性取走）
    pub(crate) fn take_pending_notices(&mut self) -> Vec<ViewedMessage> {
        std::mem::take(&mut self.pending_notices)
    }

    /// 恢复时整表替换（derive_messages 的重放产物喂进来）
    pub(crate) fn set_context(&mut self, context: Vec<ViewedMessage>) {
        self.context = context;
    }

    /// 内存上下文（pipeline 组装读；治理全程带来源）
    pub(crate) fn context(&self) -> &[ViewedMessage] {
        &self.context
    }

    /// 消息投影（对外只读接口：session.get RPC 等 UI 侧回看历史用；
    /// 剥掉来源——来源是治理信息，不是展示信息）
    pub fn context_messages(&self) -> Vec<Message> {
        self.context.iter().map(|v| v.message.clone()).collect()
    }

    /// 应用压缩折叠：context = 摘要 + 保留尾部（原样保来源）+ 快照之后新增的条目。
    /// retained_tail 是纯 Message（压缩产物）——尾部来源在快照中对应条目上，
    /// 折叠时从原上下文找回，避免压缩管线重复搬运来源信息。
    /// 过期守卫：base_len 超过当前长度说明快照之后发生过其他折叠（如 hard 线
    /// 同步兜底先落地），本结果基于的快照已不存在——应用会错切区间、丢消息，
    /// 丢弃返回 false（调用方记日志，不记应用效果）
    pub(crate) fn apply_compact_to_context(&mut self, outcome: &CompactOutcome) -> bool {
        if outcome.base_len > self.context.len() {
            return false;
        }
        let appended: Vec<ViewedMessage> =
            self.context.get(outcome.base_len..).unwrap_or_default().to_vec();
        // 尾部来源找回：尾部在快照中的位置是 [base_len - tail.len() .. base_len]
        // （summarize 的切分：split_point = base_len - keep_tail）
        let tail_sources: Vec<Option<MessageSource>> = self.context
            .get(outcome.base_len.saturating_sub(outcome.retained_tail.len())..outcome.base_len)
            .unwrap_or_default()
            .iter()
            .map(|v| v.source)
            .collect();
        let mut next = Vec::with_capacity(outcome.retained_tail.len() + appended.len() + 1);
        next.push(ViewedMessage::new(outcome.summary.clone(), Some(MessageSource::Compact)));
        for (msg, source) in outcome.retained_tail.iter().zip(tail_sources) {
            next.push(ViewedMessage::new(msg.clone(), source));
        }
        next.extend(appended);
        self.context = next;
        // 计量锚点失效：last_input_tokens 对应的输入（折叠前的大上下文）已不存在，
        // 保留它会让 used = max(新估算, 旧锚点) 恒取旧值——每次成功压缩都被误判压不动
        self.usage_state.reset_anchor();
        true
    }

    /// 行动前组装：预算预判（超阈值先压缩）→ 分层组装 → 计量。
    /// 永远不带超限上下文去调 LLM。见 pipeline::assemble。
    pub async fn assemble(&mut self, req: AssembleRequest) -> AssembledContext {
        pipeline::assemble(self, req).await
    }

    /// 计量校准：provider 返回真实 usage 时对账（估算漂移纠正）
    pub fn calibrate(&mut self, input_tokens: u32, output_tokens: u32) {
        self.usage_state.calibrate(input_tokens, output_tokens);
    }

    /// 快照：TUI ctx% 与 AgentEvent::Usage 的单一来源（含后台压缩状态）
    pub fn snapshot(&self) -> UsageSnapshot {
        self.usage_state.snapshot(self.max_context_tokens, self.compact_status())
    }

    /// 记账填满（超窗兜底：provider 报告超长后由 loop 调用，见 usage.rs 的同名方法）
    pub(crate) fn usage_fill_to_max(&mut self) {
        self.usage_state.fill_to_max(self.max_context_tokens);
    }

    // ─── 后台压缩（v2：后台预备 + step 边界替换）────────────────────

    /// 是否该起后台压缩：用量达 soft 线、无进行中任务、无待应用结果、未达压不动上限。
    /// 触发源两个（calibrate 真实 usage / assemble 出口估算），调用方共用本检查
    pub(crate) fn should_schedule_compact(&self) -> bool {
        let used = self.usage_state.snapshot(self.max_context_tokens, CompactStatus::Idle).used;
        let soft = (self.max_context_tokens as f32 * self.policy.compact_soft_threshold) as u32;
        used >= soft
            && !self.compact_state.in_flight
            && self.compact_state.pending.is_none()
            && self.compact_state.no_progress < self.policy.compact_max_retries
    }

    /// 后台任务起跑（spawn 前置位；完成或失败都会复位 in_flight）
    pub(crate) fn mark_compact_started(&mut self) {
        self.compact_state.in_flight = true;
    }

    /// 后台摘要成功：结果入待应用槽，等下一个 assemble 开头（step 边界）消费
    pub(crate) fn mark_compact_done(&mut self, outcome: CompactOutcome) {
        self.compact_state.in_flight = false;
        self.compact_state.pending = Some(outcome);
    }

    /// 后台摘要失败：复位进行中标记，下次触发可再试
    pub(crate) fn mark_compact_failed(&mut self) {
        self.compact_state.in_flight = false;
    }

    /// 取待应用结果（assemble 开头调用，取出即消费）
    pub(crate) fn take_pending_compact(&mut self) -> Option<CompactOutcome> {
        self.compact_state.pending.take()
    }

    /// 压缩状态（快照携带 → Usage 事件 → 状态栏轻量标记）
    pub(crate) fn compact_status(&self) -> CompactStatus {
        if self.compact_state.in_flight {
            CompactStatus::Running
        } else if self.compact_state.pending.is_some() {
            CompactStatus::Pending
        } else {
            CompactStatus::Idle
        }
    }

    /// 记录一次压缩应用后的效果（应用发生的那个 assemble 末尾、reestimate 之后调用）：
    /// 仍超 soft 线 = 压不动（+1），低于则清零。达上限时置警告标记
    /// （此后 should_schedule_compact 拒绝再触发，标记由 loop 取走广播）
    pub(crate) fn record_compact_effect(&mut self) {
        let used = self.usage_state.snapshot(self.max_context_tokens, CompactStatus::Idle).used;
        let soft = (self.max_context_tokens as f32 * self.policy.compact_soft_threshold) as u32;
        if used >= soft {
            self.compact_state.no_progress += 1;
            if self.compact_state.no_progress >= self.policy.compact_max_retries {
                self.compact_state.stalled = true;
            }
        } else {
            self.compact_state.no_progress = 0;
        }
    }

    /// 取走压不动警告标记（取出即清；loop 组装完这一 step 后取，广播一次）
    pub(crate) fn take_compact_stalled(&mut self) -> bool {
        std::mem::take(&mut self.compact_state.stalled)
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

    /// 对话清空（/clear）：内存上下文、计量、压缩状态、待注入队列一起归零。
    /// policy / user_context / project_doc 留着——它们是**会话属性**（模型、
    /// 预算、项目说明书），清空的是对话，不是会话。环境基线也留着，省得清空后
    /// 第一次组装又把环境快照拼进 system 尾部
    pub(crate) fn clear_conversation(&mut self) {
        self.context.clear();
        self.usage_state = UsageState::default();
        self.compact_state = CompactState::default();
        self.pending_notices.clear();
    }

    /// 环境快照比对（pipeline 每步调一次）：首次建基线、变了给注入文本、
    /// 没变什么都不做。
    ///
    /// **基线必须在这里建立**：此前是调用方先问 `has_environment_baseline`
    /// 再决定「首次进 system / 之后走注入」，而基线只在 diff 分支里赋值——
    /// 于是基线永远不存在，每步都把**当前**环境重拼进 system 尾部（system 是
    /// 整段请求的字节前缀，尾部一变后面所有历史的缓存全废），注入分支成了
    /// 死代码。状态机收进这一个方法，调用方没法写错
    pub(crate) fn observe_environment(
        &mut self,
        next: &EnvironmentSnapshot,
    ) -> EnvironmentDelta {
        let delta = match &self.last_environment {
            None => EnvironmentDelta::First,
            Some(prev) if prev != next => EnvironmentDelta::Changed(next.update_section()),
            Some(_) => return EnvironmentDelta::Unchanged,
        };
        self.last_environment = Some(next.clone());
        delta
    }

    /// 压缩（compact 模块入口）：追加 boundary（账本）+ 折叠内存上下文
    pub(crate) async fn compact(
        &mut self,
        actor: &str,
        provider: &dyn Provider,
        model: &str,
        persist: &PersistFn,
    ) -> Result<(), String> {
        compact::compact(self, actor, provider, model, persist).await
    }

    /// 计量全量重估（pipeline 组装末尾调用；按来源分账）
    pub(crate) fn usage_state_reestimate(&mut self, messages: &[ViewedMessage], system: &str) {
        self.usage_state.reestimate(messages, system);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wem_protocol::context::CompactStatus;

    fn cm_with(policy: ContextPolicy) -> ContextManager {
        ContextManager::with_max(policy, 1000)
    }

    /// 环境比对的状态机：首次建基线（调用方把快照拼进 system），之后只有
    /// **变化**才给注入文本。
    ///
    /// 曾经基线只在「变化分支」里赋值而该分支要求基线已存在——基线永远建不
    /// 起来，每步都把当前环境重拼进 system 尾部（system 是请求前缀，尾部一
    /// 变，后面所有历史的前缀缓存全废），注入分支成了死代码
    #[test]
    fn environment_baseline_is_established_on_first_observation() {
        let mut cm = cm_with(ContextPolicy::default());
        let env = EnvironmentSnapshot {
            working_dir: "/p".into(),
            git_branch: Some("main".into()),
            git_dirty: 0,
            ..Default::default()
        };
        assert!(matches!(
            cm.observe_environment(&env),
            EnvironmentDelta::First
        ));
        // 同一份快照：不再产生注入，也不再进 system
        assert!(matches!(
            cm.observe_environment(&env),
            EnvironmentDelta::Unchanged
        ));
        // 变了：给注入文本，并更新基线
        let dirty = EnvironmentSnapshot {
            git_dirty: 3,
            ..env.clone()
        };
        assert!(matches!(
            cm.observe_environment(&dirty),
            EnvironmentDelta::Changed(_)
        ));
        assert!(matches!(
            cm.observe_environment(&dirty),
            EnvironmentDelta::Unchanged
        ));
    }

    #[test]
    fn schedule_gates_and_dedup() {
        let mut cm = cm_with(ContextPolicy::default());
        // 未达 soft 线：不调度
        cm.calibrate(400, 10);
        assert!(!cm.should_schedule_compact());
        // 达 soft 线（750/1000）：调度
        cm.calibrate(800, 10);
        assert!(cm.should_schedule_compact());
        // 进行中：去重
        cm.mark_compact_started();
        assert!(!cm.should_schedule_compact());
        assert_eq!(cm.compact_status(), CompactStatus::Running);
        // 待应用槽非空：同样不调度
        cm.mark_compact_done(super::compact::CompactOutcome {
            summary: wem_protocol::message::Message::user("s"),
            retained_tail: vec![],
            base_len: 10,
        });
        assert!(!cm.should_schedule_compact());
        assert_eq!(cm.compact_status(), CompactStatus::Pending);
        // 取出即消费（状态回 Idle）
        assert!(cm.take_pending_compact().is_some());
        assert_eq!(cm.compact_status(), CompactStatus::Idle);
    }

    #[test]
    fn no_progress_counter_and_stall() {
        let mut cm = cm_with(ContextPolicy::default());
        cm.calibrate(900, 10);
        // 应用后仍超 soft 线：压不动计数累加，第 2 次（=max_retries）置警告标记
        cm.record_compact_effect();
        assert!(!cm.take_compact_stalled(), "首次未达上限，无警告");
        cm.record_compact_effect();
        assert!(cm.take_compact_stalled(), "达上限置位，取走即清");
        assert!(!cm.take_compact_stalled(), "已取走");
        // 达上限后拒绝再调度
        assert!(!cm.should_schedule_compact());
        // 用量降回线下：清零；用量已低，也不该再调度
        cm.calibrate(100, 10);
        cm.usage_state_reestimate(&[], "");
        cm.record_compact_effect();
        assert!(!cm.should_schedule_compact());
    }

    #[test]
    fn apply_compact_keeps_messages_added_after_snapshot() {
        // 差量安全：压缩跑的期间新增的消息原样保留（来源也找回）
        let mut cm = cm_with(ContextPolicy::default());
        for i in 0..6 {
            cm.append_message(wem_protocol::message::Message::user(format!("m{i}")), Some(MessageSource::User));
        }
        // 后台基于前 6 条做摘要（base_len=6，尾部保 m4/m5），压缩期间又落了 2 条
        cm.append_message(wem_protocol::message::Message::user("after-1"), Some(MessageSource::User));
        cm.append_message(wem_protocol::message::Message::user("after-2"), Some(MessageSource::ToolResult));
        let tail = vec![
            cm.context_messages()[4].clone(),
            cm.context_messages()[5].clone(),
        ];
        let outcome = CompactOutcome {
            summary: wem_protocol::message::Message::user("summary"),
            retained_tail: tail,
            base_len: 6,
        };
        assert!(cm.apply_compact_to_context(&outcome));
        let texts: Vec<String> = cm.context().iter()
            .filter_map(|v| v.message.text_content().map(str::to_string))
            .collect();
        assert_eq!(texts, vec!["summary", "m4", "m5", "after-1", "after-2"]);
        // 摘要来源 Compact；尾条来源原样找回；差量条目保原来源
        assert_eq!(cm.context()[0].source, Some(MessageSource::Compact));
        assert_eq!(cm.context()[2].source, Some(MessageSource::User));
        assert_eq!(cm.context()[4].source, Some(MessageSource::ToolResult));

        // 过期守卫：base_len 超过当前长度（期间发生过其他折叠）→ 拒绝应用
        let stale = CompactOutcome {
            summary: wem_protocol::message::Message::user("stale"),
            retained_tail: vec![],
            base_len: 999,
        };
        assert!(!cm.apply_compact_to_context(&stale));
        assert_eq!(cm.context().len(), 5, "过期结果不得改动上下文");
    }
}
