//! ContextManager — 每个 Agent 的上下文门面
//!
//! 它持有 MessageView、用量状态和压缩状态，并在每个 Step 前产出
//! ModelContext。异步准备工作在 assembly::pipeline，纯组装在 assembly::composer，
//! 摘要生成在 compaction::compact，估算和对账在 metering::usage。

use std::sync::Arc;

use wem_protocol::agent::config::AgentConfig;
use wem_protocol::agent::context::UserContext;
use wem_protocol::agent::context::{CompactStatus, ContextPolicy};
use wem_protocol::agent::message::Message;

use crate::agent::ledger::{HistoryWrite, PersistFn};
use crate::agent::provider::{Provider, TokenUsage};
use crate::agent::tools::{AgentToolSet, ToolRegistry, ToolRole};

use super::assembly::environment::EnvironmentSnapshot;
use super::assembly::{folder_doc, pipeline};
use super::compaction::{compact, decide};
use super::entry::ContextEntry;
use super::message_view::{MessageFold, MessageView};
use super::metering::usage::{ContextUsage, UsageSnapshot};
use super::metering::validate;
use super::projection;

/// 组装请求：一个 Step 所需的全部输入（调用方 = AgentLoop）
pub(crate) struct AssembleRequest {
    /// 用户上下文（打开的文档 / IDE 集成状态；环境层的文档来源）
    pub(crate) user_context: UserContext,
    /// agent 配置（含工具筛选策略和 prompt 覆盖）
    pub(crate) agent_config: AgentConfig,
    /// 进程级工具箱，本 Step 从这里解析出 AgentToolSet
    pub(crate) tools: Arc<ToolRegistry>,
    /// 当前 agent 的工具角色，用于解析本 Step 的 AgentToolSet
    pub(crate) tool_role: ToolRole,
    /// 摘要压缩用的 provider（按会话当前模型路由）。None = 模型未注册：
    /// 跳过压缩，其余照常组装——上下文组装本身不依赖 provider
    pub(crate) provider: Option<Arc<dyn Provider>>,
    /// 会话事件写入回调（boundary 写日志走账本唯一写路径）
    pub(crate) persist: PersistFn,
}

/// 只读预览下一次 Step 的组装输入。与 AssembleRequest 相同的前置输入，
/// 但不执行压缩、不修改环境基线、不调用模型。
pub(crate) struct PreviewRequest {
    pub(crate) user_context: UserContext,
    pub(crate) agent_config: AgentConfig,
    pub(crate) tools: Arc<ToolRegistry>,
    pub(crate) tool_role: ToolRole,
    pub(crate) context_budget: u32,
}

pub(crate) struct ContextPreview {
    pub(crate) context: ModelContext,
    pub(crate) usage: UsageSnapshot,
}

/// 一次模型调用的完整上下文。有序环境项与消息在构造后不再变化；占用（含本地
/// 估算）不挂在这里——它只有一个出口（ContextUsage::used），产物本身不携带
/// 第二个数字供人比较。
#[derive(Clone)]
pub(crate) struct ModelContext {
    pub(crate) entries: Vec<ContextEntry>,
}

impl ModelContext {
    /// 校验 Provider 投影所依赖的结构：固定环境前缀必须位于所有可见消息之前。
    pub(crate) fn validate(&self) -> Result<(), String> {
        let mut system_count = 0;
        let mut tool_set_count = 0;
        let mut initial_runtime_count = 0;
        let mut visible_seen = false;

        for (index, entry) in self.entries.iter().enumerate() {
            match entry {
                ContextEntry::System(_) => {
                    if index != 0 {
                        return Err("System 条目只能位于 ModelContext 首位".into());
                    }
                    system_count += 1;
                }
                ContextEntry::ToolSet(_) => {
                    if visible_seen || index != 1 || system_count != 1 {
                        return Err("ToolSet 条目只能紧跟 System，位于消息前缀".into());
                    }
                    tool_set_count += 1;
                }
                ContextEntry::Runtime { initial: true, .. } => {
                    if visible_seen || tool_set_count != 1 {
                        return Err("首次 Runtime 条目只能位于固定环境前缀".into());
                    }
                    initial_runtime_count += 1;
                }
                ContextEntry::Runtime { initial: false, .. }
                | ContextEntry::Hook(_)
                | ContextEntry::Message(_) => visible_seen = true,
            }
        }

        if system_count != 1 {
            return Err(format!(
                "ModelContext 必须包含且只包含一个 System 条目，实际 {system_count} 个"
            ));
        }
        if tool_set_count != 1 {
            return Err(format!(
                "ModelContext 必须包含且只包含一个 ToolSet 条目，实际 {tool_set_count} 个"
            ));
        }
        if initial_runtime_count > 1 {
            return Err("ModelContext 不能包含多个首次 Runtime 条目".into());
        }
        Ok(())
    }

    pub(crate) fn tool_set(&self) -> Option<&AgentToolSet> {
        self.entries.iter().find_map(|entry| match entry {
            ContextEntry::ToolSet(tool_set) => Some(tool_set),
            _ => None,
        })
    }

    /// Provider 的 system 字段：System 条目与首次 Runtime 基线拼接。
    pub(crate) fn system_prompt(&self) -> String {
        let mut system = String::new();
        for entry in &self.entries {
            match entry {
                ContextEntry::System(content) => system.push_str(content),
                ContextEntry::Runtime {
                    initial: true,
                    content,
                } => {
                    if !system.is_empty() && !content.is_empty() {
                        system.push_str("\n\n");
                    }
                    system.push_str(content);
                }
                _ => {}
            }
        }
        system
    }

    /// 按列表顺序把消息、Hook 和后续 Runtime 更新投影为 ProviderMessage。
    pub(crate) fn provider_messages(&self) -> Vec<wem_protocol::agent::message::ProviderMessage> {
        self.entries
            .iter()
            .filter_map(|entry| match entry {
                ContextEntry::Message(message) | ContextEntry::Hook(message) => {
                    Some(projection::project(message))
                }
                ContextEntry::Runtime {
                    initial: false,
                    content,
                } => Some(wem_protocol::agent::message::ProviderMessage::user(content)),
                ContextEntry::System(_)
                | ContextEntry::ToolSet(_)
                | ContextEntry::Runtime { initial: true, .. } => None,
            })
            .collect()
    }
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
    /// 连续压不动计数：应用压缩后用量仍超压缩线（compact_threshold）则 +1，低于则清零；
    /// 达到 compact_max_retries 后不再自动触发（警告已发，需换更大预算模型）
    no_progress: usize,
    /// 压不动警告待发（达上限时置位，loop 组装后取走广播一次）
    stalled: bool,
    /// 机械压缩压不住时的后台摘要请求（连同当次请求的前缀，assemble 置位，
    /// loop 取走去 spawn）
    summary_request: Option<compact::SummaryRequest>,
}

/// 已生成、待 step 边界应用的压缩结果。任务 ID 与结果绑定，
/// 消费时再与当前代际核对，避免旧任务覆盖清空/回退后的状态。
struct PendingCompact {
    job_id: u64,
    fold: MessageFold,
}

/// 上下文管理器，由 AgentRuntime 持有。MessageView 是历史重放出的有效消息；
/// 环境更新、system 和工具声明在组装 ModelContext 时现场合成。
pub(crate) struct ContextManager {
    /// 全局默认策略。会话移除 override 后必须回到这份基线。
    default_policy: ContextPolicy,
    /// 当前生效策略（会话 override 或全局默认）。
    policy: ContextPolicy,
    context_budget: u32,
    usage: ContextUsage,
    compact_state: CompactState,
    /// 内存工作视图：由事件流恢复，后续接收追加与压缩折叠。
    message_view: MessageView,
    /// 上一轮环境快照（变化检测 → <environment-update> 注入）
    last_environment: Option<EnvironmentSnapshot>,
    /// 环境基线建立时刻：system 尾部那份快照只在首次/重建时生成。易变项
    /// （git 状态、IDE 上下文）若每次变动都折回前缀，整段 prompt cache 就永远
    /// 命中不了——变化走尾部注入，只有长时间空闲后才重建基线
    env_baselined_at: Option<std::time::Instant>,
    /// 强制下次组装重建环境基线（压缩后置位：旧基线描述的是压缩前那份历史）
    env_rebaseline_pending: bool,
    /// 子 agent 占用摘要（会话在成员变化时写入）。环境采集发生在组装链路里，
    /// 那里只能看到 ContextManager，所以这份摘要跟着它走
    agent_roster: String,
    /// 用户上下文（打开的文档 / IDE 集成；环境层的来源。归这里不归
    /// AgentRuntime——它是环境信息，与组装同域）
    user_context: wem_protocol::agent::context::UserContext,
    /// 文件夹说明书（AGENTS.md 系列）缓存：会话首个 step 加载一次，
    /// 之后组装热路径不再做文件 IO（说明书在会话期视作稳定）
    folder_doc: Option<String>,

    /// 最近一次组装看到的模型名。模型切换会废弃旧摘要任务。
    turn_model: Option<String>,
    /// system 里那份工具指南（首次组装时冻结）。指南是纯文本、属于缓存前缀，
    /// 运行中新增工具就重写它等于让整段 prompt cache 作废。工具声明本身
    /// （Provider 的 tools 参数）不冻结：新工具立即补进去，模型马上能调用，
    /// 指南文字等压缩（本来就要重写上下文）或重启时再归拢
    guide_tools: Option<AgentToolSet>,
}

/// 环境快照比对结果（ContextManager::observe_environment 的返回值）
pub(crate) enum EnvironmentDelta {
    /// 首次见到环境，或到了重建时机（压缩后 / 长时间空闲）：
    /// 调用方把快照段拼进 system 尾部——这是唯一会动前缀的路径
    First,
    /// 环境变了：调用方把 update 文本注入消息流（不落账本）
    Changed(String),
    /// 没变：什么都不做
    Unchanged,
}

/// 环境基线重建间隔：空闲超过这么久才把当前环境重折回前缀。
/// 太短等于没优化（频繁动前缀 = cache 永远不命中），太长则前缀里的
/// git 分支 / 工作目录状态太陈旧；半小时是「会话里通常已换过好几轮上下文」的量级
const ENV_REBASELINE_AFTER: std::time::Duration = std::time::Duration::from_secs(30 * 60);

impl ContextManager {
    /// 预算由调用方显式给出（AgentRuntime 按当前模型声明与角色额度取最小值）
    pub(crate) fn with_max(policy: ContextPolicy, context_budget: u32) -> Self {
        Self {
            default_policy: policy.clone(),
            policy,
            context_budget,
            usage: ContextUsage::default(),
            compact_state: CompactState::default(),
            message_view: MessageView::new(),
            last_environment: None,
            env_baselined_at: None,
            env_rebaseline_pending: false,
            agent_roster: String::new(),
            user_context: wem_protocol::agent::context::UserContext::default(),
            folder_doc: None,

            turn_model: None,
            guide_tools: None,
        }
    }

    /// 文件夹说明书（首个 step 加载一次并缓存；无文件时为空串）。
    /// pipeline 组装时调用，注入 system 静态段尾部
    pub(crate) async fn folder_doc(&mut self, working_dir: &std::path::Path) -> &str {
        if self.folder_doc.is_none() {
            self.folder_doc = Some(folder_doc::load(working_dir).await);
        }
        self.folder_doc.as_deref().unwrap_or("")
    }

    pub(crate) fn cached_folder_doc(&self) -> Option<&str> {
        self.folder_doc.as_deref()
    }

    /// 用户上下文（loop 组装读；环境层来源）
    pub(crate) fn user_context(&self) -> &wem_protocol::agent::context::UserContext {
        &self.user_context
    }

    /// 更新用户上下文（update_context RPC 写这里）
    pub(crate) fn set_user_context(&mut self, ctx: wem_protocol::agent::context::UserContext) {
        self.user_context = ctx;
    }

    // ─── MessageView 的维护（持久账本 + 内存派生视图）───────────────

    /// 追加一条消息（用户输入 / 工具结果 / 助手回复）。
    /// 写日志由调用方经 persist 完成（账本唯一写路径），本方法只动内存上下文
    pub(crate) fn append_message(&mut self, message: Message) {
        self.message_view.append(message);
    }

    /// 恢复时整表替换（effective_messages 的重放产物喂进来）
    pub(crate) fn set_messages(&mut self, messages: Vec<Message>) {
        self.message_view.set(messages);
        self.usage.reset_anchor();
        self.usage.reestimate_view(self.message_view.as_slice());
    }

    /// 有效消息列表（pipeline 组装读；消息全程带来源）
    pub(crate) fn messages(&self) -> &[Message] {
        self.message_view.as_slice()
    }

    /// 导出可转交给另一个 Agent 的安全上下文快照。
    ///
    /// fork 发生在工具执行过程中时，当前消息可能含尚未拿到结果的 tool_use。
    /// 转交前统一修复配对并移除空壳消息；目标 Agent 的上下文额度仍由目标
    /// ContextManager 自己应用。
    pub(crate) fn checkpoint_messages(&self) -> Vec<Message> {
        let mut messages = self.message_view.to_vec();
        validate::sanitize_transferred_messages(&mut messages);
        messages
    }

    /// 应用一次折叠：过期就整笔丢弃（账本与视图都不动），否则先记边界再折视图。
    /// 返回 false = 这份结果过期，没应用。
    ///
    /// 过期（快照比当前视图长 = 期间发生过别的折叠，如窗口上限的同步兜底先落地）
    /// 必须在写账本之前判：账本是历史事实、视图是它的派生，写了一条「取代到
    /// 第 N 条」却折不动视图，两边从此不同源——恢复时以账本为准，会得到一份
    /// 和内存不一致的上下文，没有任何消费者修得回来。所以这里只允许「要么都
    /// 写、要么都不写」，判据只此一处
    pub(crate) fn apply_compact(
        &mut self,
        fold: MessageFold,
        persist: &PersistFn,
    ) -> Result<bool, String> {
        if !self.message_view.accepts(fold.snapshot_len) {
            tracing::warn!(
                snapshot_len = fold.snapshot_len,
                current_len = self.messages().len(),
                "压缩结果已过期（快照之后发生过其他折叠），丢弃：账本与视图都不动"
            );
            return Ok(false);
        }
        persist(HistoryWrite::Compact {
            summary: fold.summary.clone(),
            replaced_messages: fold.replaced,
        })?;
        self.message_view.fold(fold);
        // 视图换了：锚点作废，并立刻按新视图重算。只作废不重算是错的——「占了多少」
        // 会继续返回折叠前的估算，直到下一次组装（手动 /compact 之后没人补这一步，
        // 界面上就永远不降，压缩看起来白做了）
        self.usage.reset_anchor();
        self.usage.reestimate_view(self.message_view.as_slice());
        Ok(true)
    }

    /// Step 前组装：应用就绪压缩、做预算兜底、准备环境与工具，再交给
    /// Composer 投影。永远不带超限上下文去调 Provider。
    pub(crate) async fn assemble(&mut self, req: AssembleRequest) -> Result<ModelContext, String> {
        pipeline::assemble(self, req).await
    }

    pub(crate) async fn preview(&self, req: PreviewRequest) -> Result<ContextPreview, String> {
        pipeline::preview(self, req).await
    }

    /// 计量校准：provider 返回真实 usage 时对账（估算漂移纠正）
    pub(crate) fn calibrate(&mut self, usage: TokenUsage) {
        self.usage.calibrate(
            usage.input_tokens,
            usage.output_tokens,
            usage.cached_input_tokens,
            usage.cache_creation_input_tokens,
            self.context_budget,
        );
    }

    /// 快照：TUI ctx% 与 AgentEvent::Usage 的单一来源（含后台压缩状态）
    pub(crate) fn snapshot(&self) -> UsageSnapshot {
        self.usage.snapshot(
            self.context_budget,
            self.compact_status(),
            self.usage_tools_over_budget(),
        )
    }

    /// 记账填满（超窗兜底：provider 报告超长后由 loop 调用，见 usage.rs 的同名方法）
    pub(crate) fn usage_fill_to_max(&mut self) {
        self.usage.fill_to_max(self.context_budget);
    }

    /// 把一份组装产物记进计量，返回「占了多少」——压缩决策、状态栏、/status
    /// 读的都是这一个数。先记再读，读回来的才不会落后于刚组装好的视图
    pub(crate) fn reestimate(&mut self, entries: &[ContextEntry]) -> u32 {
        self.usage.reestimate_entries(entries);
        self.usage.used()
    }

    // ─── 后台压缩（后台预备 + Step 边界替换）────────────────────

    /// 机械压缩压不住：请 loop 起一次后台摘要（本步照发，结果下一步边界接上）。
    /// 连当前请求的前缀一起交出去——摘要请求复用它，缓存才命中
    pub(crate) fn request_summary(&mut self, request: compact::SummaryRequest) {
        self.compact_state.summary_request = Some(request);
    }

    /// 后台摘要此刻能不能起。判据住在这里（状态在 cm 手上），由压缩决策消费——
    /// 此前是「先请求、取走时再悄悄丢掉」：管线以为挂上了，实际没起任务
    pub(crate) fn summary_gate(&self) -> decide::SummaryGate {
        if self.compact_state.in_flight.is_some() || self.compact_state.pending.is_some() {
            return decide::SummaryGate::Busy;
        }
        if self.compact_state.no_progress >= self.policy.compact_max_retries {
            return decide::SummaryGate::Exhausted;
        }
        decide::SummaryGate::Allowed
    }

    /// 取走「需要后台摘要」请求（能不能起已由 summary_gate 判过，这里只做交接）
    pub(crate) fn take_summary_request(&mut self) -> Option<compact::SummaryRequest> {
        self.compact_state.summary_request.take()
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
    pub(crate) fn mark_compact_done(&mut self, job_id: u64, fold: MessageFold) -> bool {
        if self.compact_state.in_flight != Some(job_id) || self.compact_state.generation != job_id {
            return false;
        }
        self.compact_state.in_flight = None;
        self.compact_state.pending = Some(PendingCompact { job_id, fold });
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
    pub(crate) fn take_pending_compact(&mut self) -> Option<MessageFold> {
        let pending = self.compact_state.pending.take()?;
        (pending.job_id == self.compact_state.generation).then_some(pending.fold)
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
    /// 仍超压缩线 = 压不动（+1），低于则清零。达上限时置警告标记
    /// （此后 summary_gate 给 Exhausted，标记由 loop 取走广播）
    pub(crate) fn record_compact_effect(&mut self) {
        // 占用从唯一出口读：这里判的是「压完还超线吗」，与 decide 用同一个数
        let used = self.usage.used();
        if decide::over_line(used, self.context_budget, &self.policy) {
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

    pub(crate) fn policy(&self) -> &ContextPolicy {
        &self.policy
    }

    pub(crate) fn context_budget(&self) -> u32 {
        self.context_budget
    }

    /// system 里工具指南所依据的工具集：首次组装时冻结，此后一直用它生成
    /// 指南文字，保证 system 逐字节不变
    pub(crate) fn guide_tools(&mut self, latest: &AgentToolSet) -> AgentToolSet {
        self.guide_tools
            .get_or_insert_with(|| latest.clone())
            .clone()
    }

    /// 只读版本（预览用）：还没冻结过就按最新算，不改状态
    pub(crate) fn frozen_guide_tools(&self) -> Option<&AgentToolSet> {
        self.guide_tools.as_ref()
    }

    /// 压缩是「可以动前缀」的时机：把指南换成最新工具集，下次组装生成与当前
    /// 工具面一致的说明
    pub(crate) fn refresh_guide_tools(&mut self, latest: &AgentToolSet) {
        self.guide_tools = Some(latest.clone());
    }

    /// 设置当前 Agent 的有效上下文额度。模型窗口与角色额度已由调用方取最小值；
    /// 额度变化会作废旧代际的待应用压缩结果。
    pub(crate) fn set_context_budget(&mut self, next: u32) {
        if next != self.context_budget {
            self.context_budget = next;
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
    /// policy / user_context / folder_doc 留着——它们是会话属性（模型、
    /// 预算、文件夹说明书），清空的是对话，不是会话。环境基线也留着，省得清空后
    /// 第一次组装又把环境快照拼进 system 尾部
    pub(crate) fn clear_conversation(&mut self) {
        self.message_view.clear();
        self.usage = ContextUsage::default();
        let next_generation = self.compact_state.generation + 1;
        self.compact_state = CompactState {
            generation: next_generation,
            ..CompactState::default()
        };
    }

    /// 环境快照比对（pipeline 每步调一次）：首次建基线、变了给注入文本、
    /// 没变什么都不做。
    ///
    /// 基线必须在这里建立：此前是调用方先问 has_environment_baseline
    /// 再决定「首次进 system / 之后走注入」，而基线只在 diff 分支里赋值——
    /// 于是基线永远不存在，每步都把当前环境重拼进 system 尾部（system 是
    /// 整段请求的字节前缀，尾部一变后面所有历史的缓存全废），注入分支成了
    /// 死代码。状态机收进这一个方法，调用方没法写错
    pub(crate) fn observe_environment(&mut self, next: &EnvironmentSnapshot) -> EnvironmentDelta {
        if self.environment_baseline_due() {
            self.last_environment = Some(next.clone());
            self.env_baselined_at = Some(std::time::Instant::now());
            self.env_rebaseline_pending = false;
            return EnvironmentDelta::First;
        }
        let delta = self.environment_delta(next);
        if matches!(delta, EnvironmentDelta::Changed(_)) {
            self.last_environment = Some(next.clone());
        }
        delta
    }

    /// 与基线的比对：变了给注入文本，没变什么都不做。基线的存在与时效由
    /// environment_baseline_due 判——真实组装与预览共用这一份比对，两处各写
    /// 一遍迟早分叉（预览那份的 None 分支就已经是另一个答案）
    fn environment_delta(&self, next: &EnvironmentSnapshot) -> EnvironmentDelta {
        match &self.last_environment {
            Some(prev) if prev != next => EnvironmentDelta::Changed(next.update_section()),
            _ => EnvironmentDelta::Unchanged,
        }
    }

    /// 强制下次组装重建环境基线（压缩后调用：前缀里那份快照描述的是
    /// 压缩前那份历史，留着就是陈旧信息）
    pub(crate) fn mark_environment_stale(&mut self) {
        self.env_rebaseline_pending = true;
    }

    /// 写入子 agent 占用摘要（会话在成员名单变化时调用；空串 = 不显示）
    pub(crate) fn set_agent_roster(&mut self, summary: String) {
        self.agent_roster = summary;
    }

    /// 当前的子 agent 占用摘要（环境采集读取）
    pub(crate) fn agent_roster(&self) -> String {
        self.agent_roster.clone()
    }

    /// 基线是否该重建：从未建过、刚压缩过、长时间空闲过。
    /// 其余时候一律走尾部增量——前缀每变一次，后面所有历史都得重新缓存。
    /// 判据只此一份：真实组装与预览（/context）都用它，避免两处漂移
    fn environment_baseline_due(&self) -> bool {
        self.last_environment.is_none()
            || self.env_rebaseline_pending
            || self
                .env_baselined_at
                .is_some_and(|at| at.elapsed() >= ENV_REBASELINE_AFTER)
    }

    /// 压缩（compact 模块入口）：追加 boundary（账本）+ 折叠内存上下文
    pub(crate) async fn compact(
        &mut self,
        provider: &dyn Provider,
        persist: &PersistFn,
        prefix: Option<&compact::SummaryRequest>,
    ) -> Result<(), String> {
        compact::compact(self, provider, persist, prefix).await
    }

    pub(crate) fn preview_usage(
        &self,
        entries: &[ContextEntry],
        context_budget: u32,
        tool_schema_budget: u32,
    ) -> UsageSnapshot {
        // 同一出口的克隆：预览问的是「下一步会占多少」，不能改真实状态
        let mut state = self.usage.clone();
        state.reset_anchor();
        state.reestimate_entries(entries);
        state.snapshot(
            context_budget,
            self.compact_status(),
            state.tools_over_budget(tool_schema_budget),
        )
    }

    fn usage_tools_over_budget(&self) -> bool {
        self.usage.tools_over_budget(self.policy.tool_schema_budget)
    }

    pub(crate) fn environment_delta_for_preview(
        &self,
        next: &EnvironmentSnapshot,
    ) -> EnvironmentDelta {
        if self.environment_baseline_due() {
            return EnvironmentDelta::First;
        }
        self.environment_delta(next)
    }

    pub(crate) fn policy_for(&self, agent_config: &AgentConfig) -> ContextPolicy {
        agent_config
            .context_policy
            .clone()
            .unwrap_or_else(|| self.default_policy.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wem_protocol::agent::context::CompactStatus;
    use wem_protocol::agent::message::MessageKind;

    /// 环境基线只在首次 / 压缩后 / 长时间空闲后重建：普通变动（git 状态、
    /// IDE 上下文）走尾部增量，前缀保持不动，prompt cache 才命中得了
    #[test]
    fn environment_baseline_rebuilds_only_on_demand() {
        fn env(git_dirty: u32) -> EnvironmentSnapshot {
            EnvironmentSnapshot {
                working_dir: "L:/CCSpace/Wem".into(),
                git_branch: Some("master".into()),
                git_dirty,
                permission_mode: "bypass",
                ide_context: Some("active_file=session.rs".into()),
                agents: String::new(),
            }
        }
        let mut cm = cm_with(ContextPolicy::default());
        assert!(matches!(
            cm.observe_environment(&env(0)),
            EnvironmentDelta::First
        ));
        assert!(matches!(
            cm.observe_environment(&env(0)),
            EnvironmentDelta::Unchanged
        ));
        assert!(
            matches!(
                cm.observe_environment(&env(3)),
                EnvironmentDelta::Changed(_)
            ),
            "普通变动应走尾部增量，不能动前缀"
        );
        cm.mark_environment_stale();
        assert!(
            matches!(cm.observe_environment(&env(3)), EnvironmentDelta::First),
            "压缩后应重建基线"
        );
    }

    /// system 里那份工具指南同样只在首次 / 压缩后重建：运行中新启用来源、
    /// 注册表新增工具都不改它（指南是缓存前缀，一抖就整段失效）。声明的
    /// 结构化部分（Provider 的 tools 参数）另算——它随最新解析结果走
    #[test]
    fn tool_guide_is_frozen_until_refreshed() {
        let mut cm = cm_with(ContextPolicy::default());
        let registry = crate::agent::tools::ToolRegistry::new();
        crate::agent::tools::test_support::install_optional_source(
            &registry,
            "demo",
            "mcp__demo__probe",
        );
        let base =
            AgentToolSet::resolve(&registry, crate::agent::tools::ToolRole::Main, &[], &[], 0);
        let with_optional = AgentToolSet::resolve(
            &registry,
            crate::agent::tools::ToolRole::Main,
            &[],
            &["mcp:demo".to_string()],
            0,
        );
        assert!(with_optional.contains("mcp__demo__probe"));
        assert_eq!(cm.guide_tools(&base).defs().len(), base.defs().len());
        assert_eq!(
            cm.guide_tools(&with_optional).defs().len(),
            base.defs().len(),
            "首次冻结之后，指南不随工具面变化"
        );
        cm.refresh_guide_tools(&with_optional);
        assert_eq!(
            cm.guide_tools(&with_optional).defs().len(),
            with_optional.defs().len()
        );
    }

    fn cm_with(policy: ContextPolicy) -> ContextManager {
        ContextManager::with_max(policy, 1000)
    }

    /// 环境比对的状态机：首次建基线（调用方把快照拼进 system），之后只有
    /// 变化才给注入文本。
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

    /// 后台摘要的起跑门槛：没有在途、没有待应用、压不动未达上限。
    /// 判据是 summary_gate（决策读它），取走请求本身不再带闸门
    #[test]
    fn summary_gate_follows_in_flight_pending_and_stall() {
        let mut cm = cm_with(ContextPolicy::default());
        assert_eq!(cm.summary_gate(), decide::SummaryGate::Allowed);

        let job_id = cm.mark_compact_started();
        assert_eq!(
            cm.summary_gate(),
            decide::SummaryGate::Busy,
            "在途：不重复起"
        );
        assert_eq!(cm.compact_status(), CompactStatus::Running);

        assert!(cm.mark_compact_done(job_id, MessageFold::new("s".into(), 10, 10)));
        assert_eq!(
            cm.summary_gate(),
            decide::SummaryGate::Busy,
            "待应用：不重复起"
        );
        assert_eq!(cm.compact_status(), CompactStatus::Pending);

        // 取出即消费（状态回 Idle），闸门重新打开
        assert!(cm.take_pending_compact().is_some());
        assert_eq!(cm.summary_gate(), decide::SummaryGate::Allowed);
    }

    #[test]
    fn stale_background_result_is_rejected_after_clear() {
        let mut cm = cm_with(ContextPolicy::default());
        cm.calibrate(crate::agent::provider::TokenUsage {
            input_tokens: 800,
            output_tokens: 10,
            ..Default::default()
        });
        let old_job = cm.mark_compact_started();
        cm.clear_conversation();

        assert!(!cm.mark_compact_done(old_job, MessageFold::new("old".into(), 0, 0)));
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
        assert!(!cm.mark_compact_done(old_job, MessageFold::new("old".into(), 0, 0)));

        let switched_job = cm.mark_compact_started();
        policy.compact_keep_tail += 1;
        cm.observe_run_identity("model-b", Some(&policy));
        assert!(!cm.mark_compact_done(switched_job, MessageFold::new("old".into(), 0, 0)));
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
    fn model_context_keeps_fixed_headers_in_the_prefix_but_allows_runtime_updates() {
        let tool_set = AgentToolSet::resolve(&ToolRegistry::new(), ToolRole::Main, &[], &[], 0);
        let context = ModelContext {
            entries: vec![
                ContextEntry::System("system".into()),
                ContextEntry::ToolSet(tool_set),
                ContextEntry::Message(Message::user("hello")),
                ContextEntry::Runtime {
                    initial: false,
                    content: "folder changed".into(),
                },
                ContextEntry::Message(Message::user("next")),
            ],
        };

        assert!(context.validate().is_ok());

        let invalid = ModelContext {
            entries: vec![
                ContextEntry::System("system".into()),
                ContextEntry::Message(Message::user("hello")),
                ContextEntry::ToolSet(AgentToolSet::resolve(
                    &ToolRegistry::new(),
                    ToolRole::Main,
                    &[],
                    &[],
                    0,
                )),
            ],
        };
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn no_progress_counter_and_stall() {
        let mut cm = cm_with(ContextPolicy::default());
        cm.calibrate(crate::agent::provider::TokenUsage {
            input_tokens: 900,
            output_tokens: 10,
            ..Default::default()
        });
        // 应用后仍超压缩线：压不动计数累加，第 2 次（=max_retries）置警告标记
        cm.record_compact_effect();
        assert!(!cm.take_compact_stalled(), "首次未达上限，无警告");
        cm.record_compact_effect();
        assert!(cm.take_compact_stalled(), "达上限置位，取走即清");
        assert!(!cm.take_compact_stalled(), "已取走");
        // 达上限后不再起任务（决策读到 Exhausted 就停手，不再「请求了再丢掉」）
        assert_eq!(cm.summary_gate(), decide::SummaryGate::Exhausted);
        // 用量降回线下：清零；用量已低，也不该再调度
        cm.calibrate(crate::agent::provider::TokenUsage {
            input_tokens: 100,
            output_tokens: 10,
            ..Default::default()
        });
        cm.reestimate(&[]);
        cm.record_compact_effect();
        assert_eq!(
            cm.summary_gate(),
            decide::SummaryGate::Allowed,
            "用量降回线下后应重新允许压缩"
        );
    }

    #[tokio::test]
    async fn context_preview_does_not_mutate_runtime_state() {
        let cm = cm_with(ContextPolicy::default());
        let working_dir =
            std::env::temp_dir().join(format!("wem_context_preview_{}", std::process::id()));
        std::fs::create_dir_all(&working_dir).unwrap();
        let used_before = cm.snapshot().used;

        let preview = cm
            .preview(crate::agent::context::PreviewRequest {
                user_context: Default::default(),
                agent_config: AgentConfig {
                    model: "test".into(),
                    working_dir: working_dir.clone(),
                    ..Default::default()
                },
                tools: Arc::new(ToolRegistry::new()),
                tool_role: ToolRole::Main,
                context_budget: 1_000,
            })
            .await
            .unwrap();

        assert!(!preview.context.system_prompt().is_empty());
        assert!(preview.usage.tools_tokens > 0);
        assert_eq!(cm.snapshot().used, used_before);
        assert!(
            cm.snapshot().recent_usage.is_empty(),
            "预览不能追加 usage 样本"
        );
        assert!(cm.last_environment.is_none(), "预览不能提交环境基线");
        assert!(cm.folder_doc.is_none(), "预览不能提交文件夹说明书缓存");
        std::fs::remove_dir_all(working_dir).ok();
    }

    /// 记账替身：记下账本上写过哪几个压缩边界（判「该不该写」）
    fn compact_ledger() -> (PersistFn, Arc<std::sync::Mutex<Vec<usize>>>) {
        let written = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorder = written.clone();
        let persist: PersistFn = Arc::new(move |write: HistoryWrite| {
            if let HistoryWrite::Compact {
                replaced_messages, ..
            } = write
            {
                recorder
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(replaced_messages);
            }
            Ok(())
        });
        (persist, written)
    }

    #[test]
    fn apply_compact_keeps_messages_added_after_snapshot() {
        // 差量安全：压缩跑的期间新增的消息原样保留（来源也找回）
        let mut cm = cm_with(ContextPolicy::default());
        for i in 0..6 {
            cm.append_message(Message::user(format!("m{i}")));
        }
        // 后台基于前 6 条做摘要（快照 6 条、取代前 4 条 → 尾部保 m4/m5），
        // 压缩期间又落了 2 条
        cm.append_message(Message::user("after-1"));
        let mut after2 = Message::user("after-2");
        after2.kind = MessageKind::ToolResult;
        cm.append_message(after2);
        let (persist, ledger) = compact_ledger();

        assert!(
            cm.apply_compact(MessageFold::new("summary".into(), 4, 6), &persist)
                .unwrap()
        );
        let texts: Vec<String> = cm
            .messages()
            .iter()
            .filter_map(|m| m.text_content().map(str::to_string))
            .collect();
        assert_eq!(texts, vec!["summary", "m4", "m5", "after-1", "after-2"]);
        // 摘要来源 Compact；尾条来源原样找回；差量条目保原来源
        assert_eq!(cm.messages()[0].kind, MessageKind::Compact);
        assert_eq!(cm.messages()[2].kind, MessageKind::User);
        assert_eq!(cm.messages()[4].kind, MessageKind::ToolResult);
        assert_eq!(
            *ledger.lock().unwrap_or_else(|e| e.into_inner()),
            vec![4],
            "账本记的是被取代的条数"
        );

        // 过期守卫：快照比当前视图长（期间发生过其他折叠）→ 账本与视图都不动
        assert!(
            !cm.apply_compact(MessageFold::new("stale".into(), 0, 999), &persist)
                .unwrap()
        );
        assert_eq!(cm.messages().len(), 5, "过期结果不得改动消息列表");
        assert_eq!(
            *ledger.lock().unwrap_or_else(|e| e.into_inner()),
            vec![4],
            "过期结果不得写账本：判据落在写之前，才没有「账本已写、视图拒收」"
        );
    }

    /// 折叠一落账，「占了多少」立刻降到新视图的估算。
    /// 只清锚点不重算是错的：它会继续返回折叠前那个数，直到下一次组装——
    /// 手动 /compact 之后没人补这一步，界面上就永远不降
    #[test]
    fn fold_resets_usage_to_the_new_view() {
        let mut cm = cm_with(ContextPolicy::default());
        cm.set_messages(vec![
            Message::user("字".repeat(400)),
            Message::user("字".repeat(400)),
            Message::user("字".repeat(200)),
        ]);
        assert_eq!(cm.snapshot().used, 1_000);
        // provider 报得比估算多：锚点把占用抬到窗口上限
        cm.calibrate(crate::agent::provider::TokenUsage {
            input_tokens: 1_200,
            output_tokens: 10,
            ..Default::default()
        });
        assert_eq!(cm.snapshot().used, 1_200);

        // 前两条折成一条 10 token 的摘要，保留最后一条 200
        let (persist, _ledger) = compact_ledger();
        assert!(
            cm.apply_compact(MessageFold::new("字".repeat(10), 2, 3), &persist)
                .unwrap()
        );

        assert_eq!(
            cm.snapshot().used,
            210,
            "折叠后立刻按新视图重估：摘要 10 + 尾部 200，锚点作废"
        );
    }
}
