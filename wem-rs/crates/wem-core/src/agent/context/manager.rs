//! ContextManager — 每个 Agent 的上下文门面
//!
//! 它持有 ContextWindow、用量状态和压缩状态，并在每个 Step 前产出
//! AssembledContext。异步准备工作在 pipeline，纯投影在 composer，
//! 摘要生成在 compact，估算和对账在 usage。

use std::sync::Arc;

use wem_protocol::context::{CompactStatus, ContextPolicy};
use wem_protocol::message::Message;
use wem_protocol::session::{AgentConfig, UserContext};

use crate::agent::message_index::MessageIndex;
use crate::agent::provider::Provider;
use crate::agent::runtime::loop_runner::PersistFn;
use crate::agent::tools::{AgentToolSet, AppRegistry, ToolRole};

use super::compact::{self, CompactOutcome};
use super::usage::{UsageSnapshot, UsageState};
use super::window::ContextWindow;
use super::{EnvironmentSnapshot, pipeline};

/// 组装请求：一个 Step 所需的全部输入（调用方 = AgentLoop）
pub struct AssembleRequest {
    /// 用户上下文（打开的文档 / IDE 集成状态；环境层的文档来源）
    pub user_context: UserContext,
    /// agent 配置（含工具筛选策略和 prompt 覆盖）
    pub agent_config: AgentConfig,
    /// 进程级工具箱，本 Step 从这里解析出 AgentToolSet
    pub tools: Arc<AppRegistry>,
    /// 当前 agent 的工具角色，用于解析本 Step 的 AgentToolSet
    pub tool_role: ToolRole,
    /// 摘要压缩用的 provider（按会话当前模型路由）。None = 模型未注册：
    /// 跳过压缩，其余照常组装——上下文组装本身不依赖 provider
    pub provider: Option<Arc<dyn Provider>>,
    /// 会话事件写入回调（boundary 写日志走账本唯一写路径）
    pub persist: PersistFn,
}

/// 组装产物：本 Step 发给 Provider 的冻结输入。system、messages、tool_set
/// 和本地估算在构造后不再变化；计量快照与压缩警告由 ContextManager 单独提供。
/// Clone 供模型容灾切换时复用同一份输入。
#[derive(Clone)]
pub struct AssembledContext {
    pub system: String,
    pub messages: Vec<wem_protocol::message::ProviderMessage>,
    /// 本 Step 冻结的工具集：声明和执行共用同一份。
    pub tool_set: AgentToolSet,
    /// 本 Step 冻结时的本地估算；provider 返回真实用量后再校准。
    pub estimated_tokens: u32,
}

/// 后台压缩的状态（后台预备 + Step 边界替换；全部内存态，不持久化——
/// boundary 写日志才是持久事实，这里只管「跑没跑、有没有就绪结果」）
#[derive(Default)]
pub(crate) struct CompactState {
    /// 压缩代际。新任务、清空、回退、模型/策略切换都会推进它；
    /// 迟到的旧任务即使成功，也不能写入新代际的待应用槽。
    generation: u64,
    /// 后台摘要任务进行中的任务 ID（触发去重：进行中不再起第二个）。
    in_flight: Option<u64>,
    /// 待应用：摘要完成，等下一个 assemble 开头（step 边界）消费。
    /// 摘要结果不能在完成时刻直接写日志——配对不变量要求 boundary 只落在
    /// tool_use↔tool_result 配对完整边界，step 开始处天然安全
    pending: Option<PendingCompact>,
    /// 连续压不动计数：应用压缩后用量仍超 soft 线则 +1，低于则清零；
    /// 达到 compact_max_retries 后不再自动触发（警告已发，需换大窗口模型）
    no_progress: usize,
    /// 压不动警告待发（达上限时置位，loop 组装后取走广播一次）
    stalled: bool,
}

/// 已生成、待 step 边界应用的压缩结果。任务 ID 与结果绑定，
/// 消费时再与当前代际核对，避免旧任务覆盖清空/回退后的状态。
struct PendingCompact {
    job_id: u64,
    outcome: CompactOutcome,
}

/// 上下文管理器，由 AgentRuntime 持有。ContextWindow 是消息历史重放出的
/// 当前工作视图；环境更新等只影响本次请求的内容在组装时现场合成。
pub struct ContextManager {
    /// 全局默认策略。会话移除 override 后必须回到这份基线。
    default_policy: ContextPolicy,
    /// 当前生效策略（会话 override 或全局默认）。
    policy: ContextPolicy,
    max_context_tokens: u32,
    usage_state: UsageState,
    compact_state: CompactState,
    /// 内存工作视图：由事件流恢复，后续接收追加与压缩折叠。
    window: ContextWindow,
    /// 上一轮环境快照（变化检测 → <environment-update> 注入）
    last_environment: Option<EnvironmentSnapshot>,
    /// 用户上下文（打开的文档 / IDE 集成；环境层的来源。归这里不归
    /// AgentRuntime——它是环境信息，与组装同域）
    user_context: wem_protocol::session::UserContext,
    /// 项目说明书（AGENTS.md 系列）缓存：会话首个 step 加载一次，
    /// 之后组装热路径不再做文件 IO（说明书在会话期视作稳定）
    project_doc: Option<String>,
    /// 最近一次组装看到的模型名。模型切换会废弃旧摘要任务。
    turn_model: Option<String>,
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
            default_policy: policy.clone(),
            policy,
            max_context_tokens,
            usage_state: UsageState::default(),
            compact_state: CompactState::default(),
            window: ContextWindow::new(),
            last_environment: None,
            user_context: wem_protocol::session::UserContext::default(),
            project_doc: None,
            turn_model: None,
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

    // ─── ContextWindow 的维护（产生点一个动作两步：persist 账本 + 这里 append）──

    /// 追加一条消息（用户输入 / 工具结果 / 助手回复）。
    /// 写日志由调用方经 persist 完成（账本唯一写路径），本方法只动内存上下文
    pub(crate) fn append_message(&mut self, message: Message) {
        self.window.append(message);
    }

    /// 恢复时整表替换（effective_messages 的重放产物喂进来）
    pub(crate) fn set_window(&mut self, window: Vec<Message>) {
        self.window.set(window);
    }

    /// 工作窗口（pipeline 组装读；消息全程带来源）
    pub(crate) fn window(&self) -> &[Message] {
        self.window.as_slice()
    }

    /// 窗口里的消息（对外只读接口：session.get RPC 等 UI 侧回看历史用）
    pub fn window_messages(&self) -> Vec<Message> {
        self.window.to_vec()
    }

    /// 当前窗口的分类统计，不克隆消息正文。
    pub fn window_index(&self) -> MessageIndex {
        MessageIndex::from_messages(self.window.as_slice())
    }

    /// 应用压缩折叠：窗口变为摘要 + 保留尾部 + 快照之后新增的条目。
    /// retained_tail 是纯 Message（压缩产物）——尾部来源在快照中对应条目上，
    /// 折叠时从原上下文找回，避免压缩管线重复搬运来源信息。
    /// 过期守卫：base_len 超过当前长度说明快照之后发生过其他折叠（如 hard 线
    /// 同步兜底先落地），本结果基于的快照已不存在——应用会错切区间、丢消息，
    /// 丢弃返回 false（调用方记日志，不记应用效果）
    pub(crate) fn apply_compact_to_window(&mut self, outcome: &CompactOutcome) -> bool {
        if self.window.apply_compact(outcome) {
            self.usage_state.reset_anchor();
            true
        } else {
            false
        }
    }

    /// Step 前组装：应用就绪压缩、做预算兜底、准备环境与工具，再交给
    /// Composer 投影。永远不带超限上下文去调 Provider。
    pub async fn assemble(&mut self, req: AssembleRequest) -> Result<AssembledContext, String> {
        pipeline::assemble(self, req).await
    }

    /// 计量校准：provider 返回真实 usage 时对账（估算漂移纠正）
    pub fn calibrate(&mut self, input_tokens: u32, output_tokens: u32) {
        self.usage_state.calibrate(input_tokens, output_tokens);
    }

    /// 快照：TUI ctx% 与 AgentEvent::Usage 的单一来源（含后台压缩状态）
    pub fn snapshot(&self) -> UsageSnapshot {
        self.usage_state
            .snapshot(self.max_context_tokens, self.compact_status())
    }

    /// 记账填满（超窗兜底：provider 报告超长后由 loop 调用，见 usage.rs 的同名方法）
    pub(crate) fn usage_fill_to_max(&mut self) {
        self.usage_state.fill_to_max(self.max_context_tokens);
    }

    // ─── 后台压缩（后台预备 + Step 边界替换）────────────────────

    /// 是否该起后台压缩：用量达 soft 线、无进行中任务、无待应用结果、未达压不动上限。
    /// 触发源两个（calibrate 真实 usage / assemble 出口估算），调用方共用本检查
    pub(crate) fn should_schedule_compact(&self) -> bool {
        let used = self
            .usage_state
            .snapshot(self.max_context_tokens, CompactStatus::Idle)
            .used;
        let soft = (self.max_context_tokens as f32 * self.policy.compact_soft_threshold) as u32;
        used >= soft
            && self.compact_state.in_flight.is_none()
            && self.compact_state.pending.is_none()
            && self.compact_state.no_progress < self.policy.compact_max_retries
    }

    /// 后台任务起跑（spawn 前置位；完成或失败都会复位 in_flight）。
    /// 返回本次任务 ID，完成回调必须带同一个 ID 才能写入待应用槽。
    pub(crate) fn mark_compact_started(&mut self) -> u64 {
        self.compact_state.generation += 1;
        let job_id = self.compact_state.generation;
        self.compact_state.in_flight = Some(job_id);
        job_id
    }

    /// 后台摘要成功：只有当前代际的在途任务才能进入待应用槽。
    /// 返回 false 表示结果已因清空、回退、模型/策略切换或其他任务而失效。
    pub(crate) fn mark_compact_done(&mut self, job_id: u64, outcome: CompactOutcome) -> bool {
        if self.compact_state.in_flight != Some(job_id) || self.compact_state.generation != job_id {
            return false;
        }
        self.compact_state.in_flight = None;
        self.compact_state.pending = Some(PendingCompact { job_id, outcome });
        true
    }

    /// 后台摘要失败：只复位同一任务；旧任务的迟到失败不能清掉新任务。
    pub(crate) fn mark_compact_failed(&mut self, job_id: u64) {
        if self.compact_state.in_flight == Some(job_id) {
            self.compact_state.in_flight = None;
        }
    }

    /// 取待应用结果（assemble 开头调用，取出即消费）。代际不一致的结果
    /// 直接丢弃，避免状态重置后又把旧摘要应用回来。
    pub(crate) fn take_pending_compact(&mut self) -> Option<CompactOutcome> {
        let pending = self.compact_state.pending.take()?;
        (pending.job_id == self.compact_state.generation).then_some(pending.outcome)
    }

    /// 压缩状态（快照携带 → Usage 事件 → 状态栏轻量标记）
    pub(crate) fn compact_status(&self) -> CompactStatus {
        if self.compact_state.in_flight.is_some() {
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
        let used = self
            .usage_state
            .snapshot(self.max_context_tokens, CompactStatus::Idle)
            .used;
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
        let next = model_declared.unwrap_or(wem_protocol::context::DEFAULT_MAX_CONTEXT_TOKENS);
        if next != self.max_context_tokens {
            self.max_context_tokens = next;
            self.invalidate_compact();
        }
    }

    /// 每个 Step 组装前记录当前模型与策略。模型名或策略发生变化时，
    /// 旧快照的压缩结果已经不再属于新运行配置，必须整组作废。
    pub(crate) fn observe_run_identity(
        &mut self,
        model: &str,
        policy_override: Option<&ContextPolicy>,
    ) {
        let model_changed = self
            .turn_model
            .as_deref()
            .is_some_and(|current| current != model);
        let next_policy = policy_override
            .cloned()
            .unwrap_or_else(|| self.default_policy.clone());
        let policy_changed = next_policy != self.policy;

        if model_changed || policy_changed {
            self.invalidate_compact();
        }
        self.policy = next_policy;
        self.turn_model = Some(model.to_string());
    }

    /// 作废所有在途/待应用的压缩结果。代际单调推进，不能归零，
    /// 否则旧任务 ID 可能在新状态里重新变得“有效”。
    pub(crate) fn invalidate_compact(&mut self) {
        self.compact_state.generation += 1;
        self.compact_state.in_flight = None;
        self.compact_state.pending = None;
        self.compact_state.no_progress = 0;
        self.compact_state.stalled = false;
    }

    /// 对话清空（/clear）：内存上下文、计量、压缩状态、待注入队列一起归零。
    /// policy / user_context / project_doc 留着——它们是**会话属性**（模型、
    /// 预算、项目说明书），清空的是对话，不是会话。环境基线也留着，省得清空后
    /// 第一次组装又把环境快照拼进 system 尾部
    pub(crate) fn clear_conversation(&mut self) {
        self.window.clear();
        self.usage_state = UsageState::default();
        let next_generation = self.compact_state.generation + 1;
        self.compact_state = CompactState {
            generation: next_generation,
            ..CompactState::default()
        };
    }

    /// 环境快照比对（pipeline 每步调一次）：首次建基线、变了给注入文本、
    /// 没变什么都不做。
    ///
    /// **基线必须在这里建立**：此前是调用方先问 `has_environment_baseline`
    /// 再决定「首次进 system / 之后走注入」，而基线只在 diff 分支里赋值——
    /// 于是基线永远不存在，每步都把**当前**环境重拼进 system 尾部（system 是
    /// 整段请求的字节前缀，尾部一变后面所有历史的缓存全废），注入分支成了
    /// 死代码。状态机收进这一个方法，调用方没法写错
    pub(crate) fn observe_environment(&mut self, next: &EnvironmentSnapshot) -> EnvironmentDelta {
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
        provider: &dyn Provider,
        persist: &PersistFn,
    ) -> Result<(), String> {
        compact::compact(self, provider, persist).await
    }

    /// 计量全量重估（pipeline 组装末尾调用；按来源分账）
    pub(crate) fn usage_state_reestimate(&mut self, messages: &[Message], system: &str) -> u32 {
        self.usage_state.reestimate(messages, system)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wem_protocol::context::CompactStatus;
    use wem_protocol::message::MessageKind;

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
        let job_id = cm.mark_compact_started();
        assert!(!cm.should_schedule_compact());
        assert_eq!(cm.compact_status(), CompactStatus::Running);
        // 待应用槽非空：同样不调度
        assert!(cm.mark_compact_done(
            job_id,
            super::compact::CompactOutcome {
                summary: wem_protocol::message::Message::user("s"),
                retained_tail: vec![],
                base_len: 10,
            }
        ));
        assert!(!cm.should_schedule_compact());
        assert_eq!(cm.compact_status(), CompactStatus::Pending);
        // 取出即消费（状态回 Idle）
        assert!(cm.take_pending_compact().is_some());
        assert_eq!(cm.compact_status(), CompactStatus::Idle);
    }

    #[test]
    fn stale_background_result_is_rejected_after_clear() {
        let mut cm = cm_with(ContextPolicy::default());
        cm.calibrate(800, 10);
        let old_job = cm.mark_compact_started();
        cm.clear_conversation();

        assert!(!cm.mark_compact_done(
            old_job,
            super::compact::CompactOutcome {
                summary: wem_protocol::message::Message::user("old"),
                retained_tail: vec![],
                base_len: 0,
            }
        ));
        assert!(cm.take_pending_compact().is_none());
        assert_eq!(cm.compact_status(), CompactStatus::Idle);
    }

    #[test]
    fn model_or_policy_switch_rejects_stale_background_result() {
        let mut policy = ContextPolicy::default();
        let mut cm = cm_with(policy.clone());
        cm.observe_run_identity("model-a", Some(&policy));
        let old_job = cm.mark_compact_started();

        cm.observe_run_identity("model-b", Some(&policy));
        assert!(!cm.mark_compact_done(
            old_job,
            super::compact::CompactOutcome {
                summary: wem_protocol::message::Message::user("old"),
                retained_tail: vec![],
                base_len: 0,
            }
        ));

        let switched_job = cm.mark_compact_started();
        policy.compact_keep_tail += 1;
        cm.observe_run_identity("model-b", Some(&policy));
        assert!(!cm.mark_compact_done(
            switched_job,
            super::compact::CompactOutcome {
                summary: wem_protocol::message::Message::user("old"),
                retained_tail: vec![],
                base_len: 0,
            }
        ));
    }

    #[test]
    fn removing_session_policy_override_restores_global_default() {
        let global = ContextPolicy::default();
        let mut override_policy = global.clone();
        override_policy.compact_keep_tail += 1;
        let mut cm = cm_with(global.clone());

        cm.observe_run_identity("model-a", Some(&override_policy));
        assert_eq!(cm.policy, override_policy);
        cm.observe_run_identity("model-a", None);
        assert_eq!(cm.policy, global);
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
            cm.append_message(wem_protocol::message::Message::user(format!("m{i}")));
        }
        // 后台基于前 6 条做摘要（base_len=6，尾部保 m4/m5），压缩期间又落了 2 条
        cm.append_message(wem_protocol::message::Message::user("after-1"));
        let mut after2 = wem_protocol::message::Message::user("after-2");
        after2.kind = MessageKind::ToolResult;
        cm.append_message(after2);
        let tail = vec![
            cm.window_messages()[4].clone(),
            cm.window_messages()[5].clone(),
        ];
        let outcome = CompactOutcome {
            summary: wem_protocol::message::Message::user("summary"),
            retained_tail: tail,
            base_len: 6,
        };
        assert!(cm.apply_compact_to_window(&outcome));
        let texts: Vec<String> = cm
            .window()
            .iter()
            .filter_map(|m| m.text_content().map(str::to_string))
            .collect();
        assert_eq!(texts, vec!["summary", "m4", "m5", "after-1", "after-2"]);
        // 摘要来源 Compact；尾条来源原样找回；差量条目保原来源
        assert_eq!(cm.window()[0].kind, MessageKind::Compact);
        assert_eq!(cm.window()[2].kind, MessageKind::User);
        assert_eq!(cm.window()[4].kind, MessageKind::ToolResult);

        // 过期守卫：base_len 超过当前长度（期间发生过其他折叠）→ 拒绝应用
        let stale = CompactOutcome {
            summary: wem_protocol::message::Message::user("stale"),
            retained_tail: vec![],
            base_len: 999,
        };
        assert!(!cm.apply_compact_to_window(&stale));
        assert_eq!(cm.window().len(), 5, "过期结果不得改动窗口");
    }
}
