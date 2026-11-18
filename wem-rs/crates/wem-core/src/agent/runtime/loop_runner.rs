//! Agentic Loop — 编排核心
//!
//! 给定一输入，驱动 "输入信息->LLM 思考 → 工具调用 → 结果反馈 → 再思考-" 的循环，直至LLM主动结束循环。
//!

//! ```text
//! run() 循环（主流程；旁路见下）:
//!   ┌──────────────────────────────────────┐
//!   │ 0. 排空 steer 队列（step 边界）      │
//!   │                                      │
//!   │ 1. prepare_step()                    │
//!   │    - 构建 system prompt              │
//!   │    - 截断/压缩过长的历史消息          │
//!   │                                      │
//!   │ 2. generate_model_output()           │
//!   │    - 调用 LLM（流式）                │
//!   │    - 收集文本回复 + 工具调用          │
//!   │                                      │
//!   │ 3. execute_tools()                   │
//!   │    - 权限检查                        │
//!   │    - 并行执行 Auto 工具              │
//!   │    - 顺序等待 Ask 工具的用户审批      │
//!   │                                      │
//!   │ 4. 无工具调用 → 终止判定 → 循环结束   │
//!   │    有工具调用 → 回到步骤 0            │
//!   └──────────────────────────────────────┘
//!
//! 旁路（不占步骤号，挂在上面各点）:
//! - steer：忙时入队的即时纠正，每个 step 边界（步骤 0）排空并入本轮输入
//! - 压缩触发：真实 usage 校准后 / 组装出口估算达 soft 线 → 后台压缩，
//!   下个 step 边界无感替换；provider 报超窗 → 填账 + 就地压缩 + 重发一次
//! - 容灾：主模型重试耗尽且配了备选 → 切备选重试一次（每轮至多一次）
//! - Stop hook：模型想结束时闸门（block = 强制继续；连续拒绝 3 次放行）
//! - send_to_main 提醒：子 agent 想结束但没交报告 → 注入提醒（最多 3 次；
//!   在等后台任务时放行，完成通知会唤醒它继续）
//! ```
//!
//! ## 设计要点
//!
//! - 工具并行执行：同一步中 LLM 可能返回多个 tool_call（比如同时读几个文件），它们之间没有数据依赖，用 join_all 并行执行。
//! - Provider 重试：LLM 调用失败时自动重试（指数退避），详见 retry 模块。
//! - 上下文组装与压缩：全部委托 ContextManager（见 context 模块）。
//! - 权限决策：见 permission 模块，引擎返回 Allow/Deny/Ask，用户审批结果经 apply_approval 沉淀为规则。
//! - 取消支持：通过 CancellationToken 随时中断循环。
//! - 事件广播：阶段变化、文本增量、工具调用结果经 broadcast channel 发出，daemon 转发给各客户端（WS 推送、UI 更新）。

use std::collections::HashMap;
use std::sync::Arc;

use futures::StreamExt;
use tokio::sync::Mutex;

use crate::agent::context::{AssembleRequest, ContextManager, effective_context_budget};
use crate::agent::permission::PermissionEngine;
use wem_protocol::message::{MessageKind, MessageSender};
use wem_protocol::session::{AgentKind, RunEnded, RunOutcome};

use crate::agent::provider::retry::{self, RetryPolicy};
use crate::agent::provider::{ContentBlock, GenerationEvent, Message, ProviderError, TokenUsage};
use crate::agent::sessions::history::HistoryWrite;
use crate::agent::sessions::input_commands::InputCommand;
use wem_protocol::event::{AgentEvent, AgentRunState, Phase};

use super::agent::RuntimeDeps;
use super::tool_executor::ToolCallOutcome;
use crate::agent::tools::{ToolResult, ToolRole, result::SPILL_PREVIEW_CHARS};

/// 同一批工具调用中，并发执行（只读批）的最大并行度
pub(crate) const MAX_TOOL_CONCURRENCY: usize = 8;

/// 连续失败保护阈值：连续 N 步工具调用全部失败 → 终止循环（防模型死循环烧 token）
const MAX_CONSECUTIVE_TOOL_FAILURES: u32 = 4;

/// Stop hook 连续拒绝上限：超过则强制放行（闸门有效，但不把会话锁死）
const MAX_STOP_DENIALS: u32 = 3;

/// 子 agent 忘记调 send_to_main 的提醒上限：模型不配合时继续注入只会烧 token
const MAX_SEND_TO_MAIN_NUDGES: u32 = 3;

/// 连续收到结构不完整工具调用的提醒上限：整批丢弃后让模型重试；
/// 连续失败时停止本轮，避免反复消耗 token。
const MAX_INVALID_TOOL_CALL_NUDGES: u32 = 3;

fn batch_spill_plan(lengths: &[usize], spillable: &[bool], budget: usize) -> Vec<Option<usize>> {
    debug_assert_eq!(lengths.len(), spillable.len());
    let mut used = 0usize;
    lengths
        .iter()
        .zip(spillable)
        .map(|(length, spillable)| {
            let remaining = budget.saturating_sub(used);
            if !spillable || *length <= remaining {
                used += *length;
                None
            } else {
                let preview = remaining.min(SPILL_PREVIEW_CHARS);
                used += preview;
                Some(preview)
            }
        })
        .collect()
}

fn tool_result_event_summary(result: &ToolResult) -> String {
    let cap = result
        .content
        .floor_char_boundary(result.content.len().min(16_000));
    let mut summary = if result.is_error() {
        format!("Error: {}", &result.content[..cap])
    } else {
        result.content[..cap].to_string()
    };
    if let Some(artifact) = &result.artifact {
        summary.push('\n');
        summary.push_str(&artifact.model_reference());
    }
    summary
}

/// 流事件写入回调（装配时注入：actor + 事件 → append-only 落库）。
/// 落盘键（主 = 会话 id、子 = agent_id）在构造闭包时固化，不随调用传递——
/// AgentLoop 不知道自己写哪条流，也不该知道。
pub type PersistFn = Arc<dyn Fn(HistoryWrite) -> Result<(), String> + Send + Sync>;
pub type InputPersistFn = Arc<dyn Fn(InputCommand) -> Result<(), String> + Send + Sync>;

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("Invalid loop phase transition: {0}")]
    InvalidPhaseTransition(String),

    #[error("Provider request failed: {0}")]
    ProviderError(String),

    #[error("Event log write failed: {0}")]
    EventLog(String),

    #[error("Stream processing failed: {0}")]
    StreamError(String),

    /// 内部错误（panic 隔离的出口；正常路径不应产生）
    #[error("Internal error: {0}")]
    Internal(String),

    /// 上下文超长（provider 明确报告）——run 层做填账 + 就地压缩 + 重发一次
    #[error("Context too long: {0}")]
    ContextTooLong(String),

    /// 流中断且已有产出（断流保全的出口）：partial 内容由 run 层落盘，
    /// 轮次以可恢复错误收尾（不自动重放——内容会重复）
    #[error("Stream interrupted with partial output")]
    StreamInterrupted { text: String, thinking: String },
}

/// 从 panic payload 提取可读信息（panic! 的 &str 与 String 两种形态）。
/// 循环层与工具层的隔离出口共用（runtime 域内）
pub(crate) fn panic_message(payload: &Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&'static str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic payload".to_string()
    }
}

/// LLM 返回的待执行工具调用
pub(crate) struct PendingToolCall {
    pub(crate) id: String,        // tool_use_id，用于将工具结果与调用配对
    pub(crate) name: String,      // 工具名称
    pub(crate) args_json: String, // 工具参数的 JSON 字符串（可能跨多个 delta 片段拼接）
    /// 名字兼容层的说明（模型写的是别名/拼写差异，入口已映射到规范名）。
    /// 执行结束后随结果回灌，让模型下一轮直接用对名字
    pub(crate) name_note: Option<String>,
}

/// 只筛结构上无法执行的调用：参数必须是完整 JSON 对象。
/// 参数合法但工具语义失败（路径不存在、补丁冲突等）仍走正常结果回传。
fn malformed_tool_calls(tool_calls: &[PendingToolCall]) -> Vec<String> {
    tool_calls
        .iter()
        .filter_map(
            |call| match crate::agent::tools::args::parse(&call.args_json) {
                Ok(parsed) if parsed.value.is_object() => None,
                Ok(_) => Some(format!("{}: 参数不是 JSON 对象", call.name)),
                Err(error) => Some(format!("{}: {error}", call.name)),
            },
        )
        .collect()
}

/// 一次模型调用的完整输入（step 级定格快照）。
/// 装本 Turn 已解析的 Provider 与本 Step 的上下文。工作目录仍由执行侧从
/// runtime 现取；工具集合随上下文冻结，声明与执行共用同一份
struct StepInput {
    // 怎么调（本步定格）
    model: String,
    /// 本 Turn 解析出的 Provider；None = 模型未注册
    provider: Option<Arc<dyn crate::agent::provider::Provider>>,

    /// 给模型什么：ContextManager 的组装产物整体收进来（system + messages
    /// + AgentToolSet）。不拆成散件——上下文是一件事，拆分等于重复一遍组装
    context: crate::agent::context::ModelContext,
}

/// 一个 Turn 固定的模型路由与生成配置。Turn 内的所有 Step 共用；
/// 外部修改会话模型或思考档位只影响下一个 Turn。
struct TurnModel {
    model: String,
    provider: Option<Arc<dyn crate::agent::provider::Provider>>,
    context_budget: u32,
    agent_config: wem_protocol::session::AgentConfig,
}

/// LLM 单次响应的解析结果
struct ModelOutput {
    text_response: String,              // LLM 的文本回复
    thinking: String,                   // 思考链全文（工具步必须回传，见 message.rs 头注释）
    thinking_signature: Option<String>, // 思考签名（Anthropic 系；落盘后原样回传）
    tool_calls: Vec<PendingToolCall>,   // LLM 请求的工具调用列表
    usage: Option<TokenUsage>,          // 本次调用的 token 用量（供状态栏显示）
}

/// 一次消息的循环执行体：每条消息新建实例，跑完即弃（Session 的 start_chat
/// spawn 后自生自灭）。跨步延续的状态（计量、审批等待、消息历史）不住在实例里，
/// 住在下面各字段指向的共享容器里——实例无状态，随手扔。
pub struct AgentLoop {
    /// 会话 id（消息历史寻址；Session 句柄已退役——运行期只需要 id）
    session_id: String,
    /// 本 loop 属于哪个 agent（None = 主 agent；子 agent 写日志与广播都带它）
    pub(crate) agent_id: Option<String>,
    /// 共享执行依赖（models/tools/context_limits/execution/hooks/stats/
    /// event_tx/persist_fn/input_persist_fn/history）——与 AgentRuntime 的
    /// deps 同源，组装点（prepare_run_locked）一次传入
    pub(crate) deps: RuntimeDeps,
    /// 权限引擎（deny/ask 黑名单 + 危险路径保护；daemon 级）
    pub(crate) permission: Arc<Mutex<PermissionEngine>>,
    /// 上下文管理器（组装/压缩/计量；会话级，跨 loop 存活，窗口上限从 snapshot 拿）
    pub(crate) context_manager: Arc<Mutex<ContextManager>>,
    /// LLM 调用重试策略
    retry_policy: RetryPolicy,
    /// 当前轮的取消令牌（runtime 轮级令牌的 clone；deliver 起每一轮都会换
    /// 新令牌——一次性信号，不换则上一轮 abort 的旧令牌会让本轮起步即退出）
    pub(crate) cancel: tokio_util::sync::CancellationToken,
    /// 会话运行时状态（审批等待 / 请求去重；会话级）
    pub(crate) runtime: Arc<Mutex<crate::agent::runtime::AgentRuntime>>,
    /// 本轮编辑快照状态（见 SnapshotTurnState）。与实例同生命周期——
    /// 一个实例跑一轮 run，实例新建即新一轮
    pub(crate) snapshot_state: Arc<std::sync::Mutex<SnapshotTurnState>>,
}

/// 本轮编辑快照状态：(快照点 id, 已存文件集)；None = 本轮尚未发生编辑
pub(crate) type SnapshotTurnState = Option<(String, std::collections::HashSet<std::path::PathBuf>)>;

impl AgentLoop {
    fn persist(&self, write: HistoryWrite) -> Result<(), AgentError> {
        (self.deps.persist_fn)(write).map_err(AgentError::EventLog)
    }

    async fn persist_message(&self, message: Message) -> Result<(), AgentError> {
        self.persist(HistoryWrite::Message(message.clone()))?;
        self.context_manager.lock().await.append_message(message);
        Ok(())
    }

    /// 在 Turn 开始时冻结 Provider、模型、上下文窗口和生成参数。
    /// 运行期间修改会话配置，只影响下一个 Turn。
    async fn resolve_turn_model(&self) -> TurnModel {
        let agent_config = {
            let rt = self.runtime.lock().await;
            rt.config.clone()
        };
        let (model, provider, model_window) = {
            let registry = self.deps.models.read().unwrap_or_else(|e| e.into_inner());
            // 空串落默认模型的判据走注册表的单一帮手，窗口顺带取回：
            // 路由失败时窗口按 requested 算（config.model 可能是空串或
            // 未注册名，一律落回全局默认——与成功路径同源）
            let (requested, requested_window) = registry.resolve_window(&agent_config.model);
            let requested = requested.to_string();
            match registry.resolve_route(&requested, &agent_config) {
                Ok((model, provider)) => {
                    let context_budget = registry.context_budget(&model);
                    (model, Some(provider), context_budget)
                }
                Err(error) => {
                    // 路由失败的原因要留痕：模型未注册 / provider 消失，
                    // 下游 generate_model_output 报「模型未注册」时能对上因
                    tracing::warn!(model = %agent_config.model, %error, "模型路由失败");
                    (requested, None, requested_window)
                }
            }
        };
        let context_budget = {
            let limits = self
                .deps
                .context_limits
                .read()
                .unwrap_or_else(|e| e.into_inner());
            effective_context_budget(
                if self.agent_id.is_some() {
                    AgentKind::Sub
                } else {
                    AgentKind::Main
                },
                model_window,
                &limits,
            )
        };
        TurnModel {
            model,
            provider,
            context_budget,
            agent_config,
        }
    }

    /// 循环阶段的转换守卫：advance_phase 每次推进前检查，只允许相邻阶段
    /// 之间的合法转移，拦截跳步。直接用协议层的 Phase 枚举（它本来就要
    /// 广播给客户端），不另设内部枚举。
    fn can_transition(from: Phase, to: Phase) -> bool {
        use Phase::*;

        if from == to {
            return true;
        }

        matches!(
            (from, to),
            (Initializing, PreparingStep)
                | (Initializing, Cancelled)
                | (Initializing, Failed)
                | (PreparingStep, GeneratingModel)
                | (PreparingStep, Completed)
                | (PreparingStep, Cancelled)
                | (PreparingStep, Failed)
                | (GeneratingModel, ExecutingTools)
                | (GeneratingModel, Completed)
                | (GeneratingModel, Cancelled)
                | (GeneratingModel, Failed)
                | (ExecutingTools, PreparingStep)
                | (ExecutingTools, Cancelled)
                | (ExecutingTools, Failed)
        )
    }

    /// 依赖单包直传（RuntimeDeps 与 AgentRuntime 的 deps 同源）。本实例
    /// 特有的是身份（session_id/agent_id）、轮级令牌、agent 级的权限与
    /// 上下文管理器、runtime 句柄
    pub(crate) fn new(
        session_id: String,
        agent_id: Option<String>,
        deps: RuntimeDeps,
        cancel: tokio_util::sync::CancellationToken,
        context_manager: Arc<Mutex<ContextManager>>,
        permission: Arc<Mutex<PermissionEngine>>,
        runtime: Arc<Mutex<crate::agent::runtime::AgentRuntime>>,
    ) -> Self {
        Self {
            session_id,
            agent_id,
            deps,
            permission,
            context_manager,
            retry_policy: RetryPolicy::default(),
            cancel,
            runtime,
            snapshot_state: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    /// 阶段推进器：把循环从当前阶段推进到下一个阶段。
    /// 过守卫（can_transition 查合法转移图，拦跳步）→ 广播 PhaseChanged
    /// 给客户端（UI 的过程显示）→ 更新 current。非法转移返回错误，
    /// 调用点的 ? 会打断整个 run。
    /// phase 是 run() 的局部变量（不是 self 字段）：生命周期跟着一次 run 走。
    /// send 的返回值故意丢弃——没有订阅者时广播失败，事件尽力送达即可。
    fn advance_phase(&self, current: &mut Phase, next: Phase) -> Result<(), AgentError> {
        if Self::can_transition(*current, next) {
            let _ = self
                .deps
                .event_tx
                .send(AgentEvent::PhaseChanged { phase: next });
            *current = next;
            Ok(())
        } else {
            Err(AgentError::InvalidPhaseTransition(format!(
                "{:?} -> {:?}",
                *current, next
            )))
        }
    }

    /// Agent 循环的入口方法。
    ///
    /// 将用户消息加入会话历史，然后进入不限步数的循环（靠模型不再调用工具结束）：
    /// 准备输入 → 调用 LLM → 执行工具 → 如果有工具调用则继续循环，否则完成。
    /// panic 隔离在此收口：循环或工具里未捕获的 panic 转成普通失败
    ///（错误事件 + 落定 + 状态回退），会话不再悬挂在 Running。
    pub async fn run(&self, initial_message: Option<Message>) -> Result<(), AgentError> {
        let started = std::time::Instant::now();
        let inner = std::panic::AssertUnwindSafe(self.run_inner(initial_message));
        let result = match futures::FutureExt::catch_unwind(inner).await {
            Ok(result) => result,
            Err(payload) => {
                let reason = panic_message(&payload);
                tracing::error!(reason = %reason, "agent loop panicked");
                let err = AgentError::Internal(format!("panic: {reason}"));
                Err(self.settle_failed(err).await)
            }
        };
        // 收口日志：所有终结点（完成/取消/失败/panic）都经过这里——
        // 「这一轮干了多久、成没成」有单一记录点
        tracing::info!(
            session = %self.session_id,
            agent = %self.agent_id.as_deref().unwrap_or("main"),
            elapsed_ms = started.elapsed().as_millis() as u64,
            ok = result.is_ok(),
            "loop end"
        );
        result
    }

    /// 循环本体（run 的隔离外壳之内的实现）
    async fn run_inner(&self, initial_message: Option<Message>) -> Result<(), AgentError> {
        tracing::info!(
            session = %self.session_id,
            agent = %self.agent_id.as_deref().unwrap_or("main"),
            "loop start"
        );
        let mut phase = Phase::Initializing;

        let session_id = self.session_id.clone();
        {
            // 入口排空（空闲起轮时队列里积压的条目 / 竞态窗口里入队的）：
            // 先于本条消息落位，保持「排队的在前、新说的在后」时序。
            // 运行中新入队的由 step 边界排空处理
            let drained = { self.runtime.lock().await.claim_next_step() };
            self.persist_queued_inputs(drained).await?;
            // 触发消息（含附件的多模态消息）；None = 消息已由调用方注入
            //（子 agent 落定通知 / bash 完成），这里只启动 loop，不再追加。
            // 一个动作两步：persist 落账本（首条用户消息在回调内部触发物化）
            // + append 进管理器内存上下文（带来源）
            if let Some(msg) = initial_message {
                // UserPromptSubmit hook：block = 拒收本轮；additionalContext = 附加上下文
                let hooks = self
                    .deps
                    .hooks
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let msg = if hooks.has_hooks_for(crate::agent::hooks::HookEvent::UserPromptSubmit) {
                    let text = msg.text_content().unwrap_or_default().to_string();
                    let payload = serde_json::json!({
                        "event": "user_prompt_submit",
                        "session_id": session_id,
                        "prompt": text,
                    });
                    let outcome = hooks
                        .run(
                            crate::agent::hooks::HookEvent::UserPromptSubmit,
                            None,
                            &payload,
                        )
                        .await;
                    if let crate::agent::hooks::HookDecision::Block(reason) = outcome.decision {
                        return Err(self
                            .settle_failed(AgentError::ProviderError(format!(
                                "输入被 UserPromptSubmit hook 拒绝：{reason}"
                            )))
                            .await);
                    }
                    match outcome.additional_context {
                        Some(ctx) => {
                            // v1：附加上下文拼在用户消息前部（注入区集成随 hook 批次）
                            let mut content = vec![ContentBlock::Text {
                                text: format!("[hook context] {ctx}"),
                            }];
                            content.extend(msg.content);
                            Message {
                                sender: msg.sender,
                                kind: msg.kind,
                                content,
                                created_at_ms: msg.created_at_ms,
                            }
                        }
                        None => msg,
                    }
                } else {
                    msg
                };
                self.persist_message(msg).await?;
            }
            self.runtime.lock().await.set_state(AgentRunState::Running);
        }
        let mut turn_model = self.resolve_turn_model().await;
        self.advance_phase(&mut phase, Phase::PreparingStep)?;

        // 不限执行步数：靠"模型不再调用工具"结束（编码 agent 不设硬上限）。
        // 但加连续失败保护：模型持续产生失败工具调用（调错工具/坏参数/路径不存在）
        // 会无限重试烧 token——连续 N 步全失败即终止（对标 Codex guardian/rollout 兜底）。
        let mut step = 0u32;
        let mut consecutive_failures = 0u32;
        // Stop hook 的防死循环计数（连续拒绝超限后放行）
        let mut stop_denials = 0u32;
        // 「子 agent 没调 send_to_main」的提醒次数：模型不配合时无限注入会持续
        // 烧 token——超限后放行本轮（与 stop_denials 同一套兜底思路）
        let mut send_to_main_nudges = 0u32;
        let mut invalid_tool_call_nudges = 0u32;
        // 容灾：本轮是否已切过备选模型（只切一次）
        let mut fallback_tried = false;
        // token 预算（会话级快照，loop 期间不变）
        let budget_tokens = self.runtime.lock().await.config.budget_tokens;
        let mut budget_used = 0u64;
        loop {
            if self.cancel.is_cancelled() {
                self.advance_phase(&mut phase, Phase::Cancelled)?;
                self.finish_completed(RunOutcome::Cancelled).await;
                return Ok(());
            }

            // 排空 steer 队列（step 边界，组装之前——02 末节排空点 1）：
            // 运行中/审批挂起期间入队的即时纠正，在这个安全点并入本轮输入。
            // 排空落 InputClaimed 对账；消息本身以正常 user 消息进流
            let steered = { self.runtime.lock().await.claim_next_step() };
            self.persist_queued_inputs(steered).await?;

            let input = self.prepare_step(&turn_model).await?;
            // 请求发出前先广播一次估算用量：头栏 ctx% 在发消息后立刻反映本步
            // 组装后的占用，而不是等整步完成（长回复期间头栏静止 = 「不及时」）
            self.broadcast_usage(TokenUsage::default()).await;

            // max_steps = 0 表示不限（UI 只显示当前 step）
            let _ = self
                .deps
                .event_tx
                .send(AgentEvent::StepProgress { step, max_steps: 0 });
            step += 1;
            self.deps.stats.record_step();

            self.advance_phase(&mut phase, Phase::GeneratingModel)?;
            let mut output = match self.generate_model_output(&input).await {
                Ok(output) => output,
                Err(AgentError::ContextTooLong(msg)) => {
                    // 超窗兜底：填账 → 就地压缩 →
                    // 重新组装（旧组装产物已超长，必须重来）→ 重发一次；
                    // 任一子步不成就走普通失败路径，不做重发（防空转）
                    tracing::warn!(%msg, "上下文超长：填账 + 就地压缩后重发一次");
                    let retry = if self.recover_context_overflow(&input).await {
                        let retry_input = self.prepare_step(&turn_model).await?;
                        self.broadcast_usage(TokenUsage::default()).await;
                        self.generate_model_output(&retry_input).await
                    } else {
                        Err(AgentError::ContextTooLong(msg))
                    };
                    match retry {
                        Ok(output) => output,
                        Err(e) => {
                            self.advance_phase(&mut phase, Phase::Failed)?;
                            return Err(self.settle_failed(e).await);
                        }
                    }
                }
                Err(AgentError::StreamInterrupted { text, thinking }) => {
                    // 断流保全：已产出内容落盘为
                    // assistant 消息（保住内容），轮次以可恢复错误收尾——
                    // 用户回「继续」即可接续。不自动重放：内容会重复
                    let mut content_blocks = Vec::new();
                    if !thinking.is_empty() {
                        // 断流保全：签名随流断开没拿到，按无签名落盘（回传时走空签名形态）
                        content_blocks.push(ContentBlock::Thinking {
                            text: thinking,
                            signature: None,
                        });
                    }
                    if !text.is_empty() {
                        content_blocks.push(ContentBlock::Text { text });
                    }
                    let msg = Message::from_parts(
                        MessageSender::new(MessageSender::ASSISTANT),
                        MessageKind::Assistant,
                        content_blocks,
                    );
                    self.persist_message(msg).await?;
                    self.advance_phase(&mut phase, Phase::Failed)?;
                    return Err(self
                        .settle_failed(AgentError::ProviderError(
                            "网络中断：本次已生成的内容已保留，回复「继续」可接续".to_string(),
                        ))
                        .await);
                }
                Err(e) if !fallback_tried => {
                    // 容灾（3.4）：主模型失败（重试已耗尽）且配了备选——切备
                    // 重试一次（同一份组装产物；备选也败则走普通失败）。只切一次
                    // 备选解析只做一次：models 是热重载注册表，guard 与 body
                    // 各查一次的间隙里备选可能消失，不能靠「上面刚判过」兜底
                    if let Some(retry_input) = self.fallback_input(&input, &turn_model).await {
                        fallback_tried = true;
                        tracing::warn!(error = %e, fallback = %retry_input.model, "主模型失败，切备选模型重试");
                        let _ = self.deps.event_tx.send(AgentEvent::SystemNotice {
                            text: format!(
                                "主模型调用失败（{e}），已切换备选模型 {} 重试",
                                retry_input.model
                            ),
                        });
                        match self.generate_model_output(&retry_input).await {
                            Ok(output) => output,
                            Err(e2) => {
                                self.advance_phase(&mut phase, Phase::Failed)?;
                                return Err(self.settle_failed(e2).await);
                            }
                        }
                    } else {
                        self.advance_phase(&mut phase, Phase::Failed)?;
                        return Err(self.settle_failed(e).await);
                    }
                }
                Err(e) => {
                    self.advance_phase(&mut phase, Phase::Failed)?;
                    return Err(self.settle_failed(e).await);
                }
            };

            // 名字兼容层（入口只做一次）：模型写别名/拼写差异（read、bash、
            // FileRead）时映射到本步工具集的规范名。映射后的名字进历史、
            // 进权限判定、进执行——下游只见规范名，各查各的名字必漂移；
            // 说明随调用携带，执行后回灌给模型（下一轮直接用对名字）
            if let Some(set) = input.context.tool_set() {
                let names: Vec<String> = set.defs().iter().map(|d| d.name.clone()).collect();
                for tc in &mut output.tool_calls {
                    if let Some((canonical, note)) =
                        crate::agent::tools::args::resolve_tool_name(&tc.name, &names)
                    {
                        tc.name = canonical;
                        tc.name_note = note;
                    }
                }
            }

            let malformed_calls = malformed_tool_calls(&output.tool_calls);
            if !malformed_calls.is_empty() {
                // 一个批次里只要有一个结构坏调用，就整批不执行：合法调用可能已经
                // 改了工作区，重试整批会造成重复副作用。
                output.tool_calls.clear();
            }
            self.persist_assistant_message(&output).await?;

            // 流式被 Ctrl+C 中断（select 分支提前 break）：不再执行工具，直接收尾。
            // 但 assistant 可能已带 tool_use 落盘——补落「已取消」的 tool_result，
            // 守住 tool_use↔tool_result 配对（否则下次组装出现孤儿 tool_use，Anthropic 端点 400）
            if self.cancel.is_cancelled() {
                if !output.tool_calls.is_empty() {
                    self.persist_cancelled_tool_results(&output.tool_calls)
                        .await?;
                }
                self.advance_phase(&mut phase, Phase::Cancelled)?;
                self.finish_completed(RunOutcome::Cancelled).await;
                return Ok(());
            }

            // 广播 token 用量。ContextManager 维护着上下文占用的估算值，
            // provider 每次返回真实用量时拿它校准估算，让两边不越漂越远。
            // provider 不返回 usage（或流被中断）也照样广播：Usage 事件里的
            // context_used / context_max 取自估算值，不依赖 provider——
            // 否则新会话第一步在 TUI 上永远看不到上下文占用。
            let usage = if let Some(u) = output.usage.as_ref().filter(|usage| usage.has_any()) {
                self.context_manager.lock().await.calibrate(*u);
                self.deps
                    .stats
                    .record_tokens(u.input_tokens as u64, u.output_tokens as u64);
                *u
            } else {
                TokenUsage::default()
            };
            // token 预算（3.4）：input+output 累计超限 → 暂停本轮并给出可操作提示
            budget_used += (usage.input_tokens + usage.output_tokens) as u64;
            if let Some(cap) = budget_tokens
                && budget_used > cap
            {
                self.advance_phase(&mut phase, Phase::Failed)?;
                return Err(self.settle_failed(AgentError::ProviderError(format!(
                    "已到单次 Run token 预算上限（{cap}）：本轮暂停。调大 wem.json 的 budget_tokens 或开新会话"
                ))).await);
            }
            self.broadcast_usage(usage).await;
            // 触发点 1（真实 usage）：校准刚完成，用量是最准的——达 soft 线
            // 即起后台压缩，下一个 step 边界应用（无感替换）
            self.maybe_schedule_compact(&input.provider, &turn_model.agent_config)
                .await;

            if !malformed_calls.is_empty() {
                invalid_tool_call_nudges += 1;
                if invalid_tool_call_nudges >= MAX_INVALID_TOOL_CALL_NUDGES {
                    self.advance_phase(&mut phase, Phase::Failed)?;
                    return Err(self
                        .settle_failed(AgentError::ProviderError(format!(
                            "模型连续 {} 次返回不完整的工具调用，最后错误：{}",
                            MAX_INVALID_TOOL_CALL_NUDGES,
                            malformed_calls.join("；")
                        )))
                        .await);
                }
                let msg = Message::from_parts(
                    MessageSender::new("runtime-nudge"),
                    MessageKind::Notice,
                    vec![ContentBlock::Text {
                        text: format!(
                            "上一条工具调用不完整，已整批丢弃且没有执行任何工具：{}。\
                             请重新发起调用；一次只调用一个工具，并确保参数是完整的 JSON 对象。",
                            malformed_calls.join("；")
                        ),
                    }],
                );
                self.persist_message(msg).await?;
                let _ = self.deps.event_tx.send(AgentEvent::SystemNotice {
                    text: "工具参数不完整，已丢弃本批调用并请求模型重试".to_string(),
                });
                continue;
            }
            invalid_tool_call_nudges = 0;

            if output.tool_calls.is_empty() {
                if self.agent_id.is_some()
                    && !self.runtime.lock().await.sent_to_main_this_run()
                    // 等待后台任务（长构建 / 测试）时允许结束本轮回 Idle：
                    // 完成通知会把它唤醒继续。不允许结束的话，它只能靠轮询
                    // task_output、反复设 timer 空转
                    && !self.has_running_background_tasks().await
                    // 提醒有次数上限：模型坚持不调 send_to_main 时，继续注入
                    // 只会一轮轮烧 token，放行并留痕更划算
                    && send_to_main_nudges < MAX_SEND_TO_MAIN_NUDGES
                {
                    send_to_main_nudges += 1;
                    // sender 用专属名而不是 system：投影层按「Notice 且非
                    // system」隐藏机器催促——它是对模型的私话，不该进对话流
                    let msg = Message::from_parts(
                        MessageSender::new("runtime-nudge"),
                        MessageKind::Notice,
                        vec![ContentBlock::Text {
                            text: "send_to_main required: call it with the complete question, progress update, or result report before finishing this run. If you are waiting on a background command, just end the run — its completion notice will wake you.".to_string(),
                        }],
                    );
                    self.persist_message(msg).await?;
                    continue;
                }
                // Stop hook（「测试不过不许停」的闸门）：block = 强制继续。
                // 防死循环：连续 3 次拒绝后第 4 次放行并广播（闸门有效但不锁死会话）
                {
                    let hooks = self
                        .deps
                        .hooks
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    if hooks.has_hooks_for(crate::agent::hooks::HookEvent::Stop) {
                        let cwd = {
                            let rt = self.runtime.lock().await;
                            rt.config.working_dir.to_string_lossy().into_owned()
                        };
                        let payload = serde_json::json!({
                            "event": "stop",
                            "session_id": session_id,
                            "cwd": cwd,
                        });
                        let outcome = hooks
                            .run(crate::agent::hooks::HookEvent::Stop, None, &payload)
                            .await;
                        if let crate::agent::hooks::HookDecision::Block(reason) = outcome.decision {
                            stop_denials += 1;
                            if stop_denials <= MAX_STOP_DENIALS {
                                // 强制继续：理由作为新输入并入
                                let msg = Message::user(format!("[stop hook] {reason}"));
                                self.persist_message(msg).await?;
                                continue;
                            }
                            let _ = self.deps.event_tx.send(AgentEvent::SystemNotice {
                                text: "Stop hook 连续拒绝 3 次，强制结束".into(),
                            });
                        }
                    }
                }
                // 终止判定（第二个投递点）：队列非空则不落定——两个档位一起
                // 取走作为新输入继续跑（按序）。「判空」与「落定」必须在同一
                // 把锁内：先判空、后落定的两步式留了一个窗口——判空之后进来
                // 的 steer 会入队，但本轮已经结束，没有人再取（滞留到下次发送）
                let leftover = {
                    let mut rt = self.runtime.lock().await;
                    let leftover = rt.drain_pending();
                    if leftover.is_empty() {
                        rt.finish_request();
                        rt.set_state(AgentRunState::Settled);
                    }
                    leftover
                };
                if !leftover.is_empty() {
                    self.persist_queued_inputs(leftover).await?;
                    turn_model = self.resolve_turn_model().await;
                    fallback_tried = false;
                    continue;
                }
                self.advance_phase(&mut phase, Phase::Completed)?;
                self.finish_completed(RunOutcome::Completed).await;
                return Ok(());
            }

            self.advance_phase(&mut phase, Phase::ExecutingTools)?;
            let tool_set = input
                .context
                .tool_set()
                .expect("ModelContext 必须包含 ToolSet");
            // args 截断防御在 execute_tools 的 Invalid 分支统一做：半截
            // JSON 直接判错回灌模型重发，配对不变量不破——每个 tool_use
            // 都有对应 tool_result
            let results = self
                .execute_tools(&output.tool_calls, &session_id, tool_set)
                .await;
            // 并发执行的结果按完成先后返回，顺序是乱的；Anthropic 系协议
            // 要求结果必须按调用的原始顺序排列，乱了端点直接拒绝请求。
            // 这里按 tool_calls 的顺序重排。
            let results = Self::reorder_tool_results(results, &output.tool_calls);
            // 单条消息聚合上限：多个合法结果加起来也不能一次塞进模型上下文。
            // read_file 等明确豁免的工具保持原样，其余结果超出预算时落盘。
            let spillable = results
                .iter()
                .map(|outcome| {
                    output
                        .tool_calls
                        .iter()
                        .find(|call| call.id == outcome.id)
                        .and_then(|call| tool_set.get(&call.name))
                        .and_then(|entry| entry.tool().result_spill_limit_chars())
                        .is_some()
                })
                .collect::<Vec<_>>();
            let results = Self::enforce_batch_budget(results, &session_id, &spillable).await;

            // 统计：把结果按 id 配对回工具名，记录每个工具的调用/失败次数
            let tool_stats: Vec<(&str, bool)> = results
                .iter()
                .map(|o| {
                    let name = output
                        .tool_calls
                        .iter()
                        .find(|tc| tc.id == o.id)
                        .map(|tc| tc.name.as_str())
                        .unwrap_or("unknown");
                    (name, o.result.is_error())
                })
                .collect();
            self.deps.stats.record_tools(&tool_stats);

            // 连续失败保护：本步所有工具调用都失败 = 模型可能陷入错误循环（调错工具名/
            // 参数/路径）。有任一成功则重置；连续 MAX 步全失败 → 终止，防无限烧 token。
            // 权限拒绝不计入失败：用户拒绝审批（或审批超时）是正常的把关，不是模型出错——
            // 连续拒绝（即使 4 次）不应误杀 agent。
            // 连续失败保护只数 Fault（工具没干成）。Denied（权限拒绝/审批
            // 被拒——用户把关）和 Done{bad}（命令失败这类结果不好）都不数：
            // 前者是正常把关，后者模型据此换招，都不该被误杀
            let all_failed =
                !results.is_empty() && results.iter().all(|o| o.result.outcome.is_fault());
            if all_failed {
                consecutive_failures += 1;
            } else {
                consecutive_failures = 0;
            }
            if consecutive_failures >= MAX_CONSECUTIVE_TOOL_FAILURES {
                // 先把失败结果落库（模型能"看到"为什么失败），再终止
                self.persist_tool_results(results).await?;
                self.advance_phase(&mut phase, Phase::Failed)?;
                return Err(self
                    .settle_failed(AgentError::ProviderError(format!(
                        "已停止：连续 {} 步工具调用全部失败（模型可能陷入错误循环）",
                        MAX_CONSECUTIVE_TOOL_FAILURES
                    )))
                    .await);
            }

            self.persist_tool_results(results).await?;
            // loop 边界信号（hook/扩展消费；UI 忽略）
            let _ = self.deps.event_tx.send(AgentEvent::LoopEnd);
            self.advance_phase(&mut phase, Phase::PreparingStep)?;
        }
    }

    /// 准备一步 LLM 调用的输入。上下文怎么组装、超限怎么压、token 怎么
    /// 计量，全部委托 ContextManager（见 context 模块）；这里只做两件事：
    /// 按模型名查 provider、把组装产物转成 StepInput。
    async fn prepare_step(&self, turn_model: &TurnModel) -> Result<StepInput, AgentError> {
        let agent_config = turn_model.agent_config.clone();
        let enabled_apps = {
            let runtime = self.runtime.lock().await;
            runtime.config.enabled_apps.clone()
        };
        let mut assemble_config = agent_config;
        // 模型路由和生成参数按 Turn 冻结；工具披露面是每 Step 重新解析的
        // 运行能力，app_set_enabled 后下一 Step 立即生效。
        assemble_config.enabled_apps = enabled_apps;
        // 用户上下文归 ContextManager（环境层），不再挂 AgentRuntime
        let user_context = self.context_manager.lock().await.user_context().clone();
        let model = turn_model.model.clone();
        let provider = turn_model.provider.clone();
        // 上下文窗口上限按当前模型重设（优先用模型声明，没有则全局默认）
        self.context_manager
            .lock()
            .await
            .set_context_budget(turn_model.context_budget);

        // 上下文只有一个出口：统一走组装器。模型未注册时 provider 为 None，
        // 组装照常产出合法上下文，到 generate_model_output 再报「模型未注册」
        let assembled = self
            .context_manager
            .lock()
            .await
            .assemble(AssembleRequest {
                user_context,
                agent_config: assemble_config,
                tools: self.deps.tools.clone(),
                tool_role: if self.agent_id.is_some() {
                    ToolRole::SubAgent
                } else {
                    ToolRole::Main
                },
                provider: provider.clone(),
                persist: self.deps.persist_fn.clone(),
            })
            .await
            .map_err(AgentError::EventLog)?;

        // 压缩压不动（达 compact_max_retries）：警告一次，此后不再自动触发。
        // 标记住在 ContextManager（组装末尾置位），这里取走广播
        if self.context_manager.lock().await.take_compact_stalled() {
            let _ = self.deps.event_tx.send(AgentEvent::SystemNotice {
                text:
                    "上下文压缩收益不足：多次压缩后仍接近窗口上限，建议切换更大窗口的模型或清理会话"
                        .to_string(),
            });
        }
        // 触发点 2（assemble 出口估算）：冷启动首步没有真实 usage 时的兜底信号
        self.maybe_schedule_compact(&provider, &turn_model.agent_config)
            .await;

        Ok(StepInput {
            model,
            provider,
            // 上下文（组装器产物整体透传）
            context: assembled,
        })
    }

    /// 广播一次用量：真实 provider 计数（缺省全 0）与上下文估算分栏——
    /// 前者进累计账，后者永远取 ContextManager 的估算值（口径只有一处）。
    /// 两个调用点：请求发出前的估算广播（in/out 全 0）与本步完成后的
    /// 真实回报
    async fn broadcast_usage(&self, usage: TokenUsage) {
        let snap = self.context_manager.lock().await.snapshot();
        let _ = self.deps.event_tx.send(AgentEvent::Usage {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            cached_input_tokens: usage.cached_input_tokens,
            cache_creation_input_tokens: usage.cache_creation_input_tokens,
            context_used: snap.used,
            context_max: snap.max,
            compact: snap.compact,
            by_kind: snap.by_kind,
        });
    }

    /// 本 agent 是否还有在跑的后台命令。
    /// 这就是子 agent 的「等待」状态：允许它结束本轮、回 Idle，
    /// 任务完成通知（steer）会在下一步边界唤醒它继续
    async fn has_running_background_tasks(&self) -> bool {
        let Some(agent_id) = self.agent_id.as_deref() else {
            return false;
        };
        self.deps
            .execution
            .tasks
            .list_for_agent(agent_id)
            .into_iter()
            .any(|task| matches!(task.status, crate::agent::tasks::TaskStatus::Running))
    }

    /// 触发后台压缩（压缩 v2）：用量达 soft 线且内部状态允许时 spawn 后台
    /// 摘要任务。两处调用（calibrate 真实 usage / assemble 出口估算）共用，
    /// 去重靠 ContextManager 内部状态位。模型路由：policy.compact_model
    /// 优先（注册表查不到时回退会话当前模型）。
    async fn maybe_schedule_compact(
        &self,
        provider: &Option<Arc<dyn crate::agent::provider::Provider>>,
        agent_config: &wem_protocol::session::AgentConfig,
    ) {
        let Some(session_provider) = provider.clone() else {
            return;
        };
        let session_cancel = self.runtime.lock().await.session_cancel.clone();
        let compact_model = {
            let cm = self.context_manager.lock().await;
            cm.policy().compact_model.clone()
        };
        // compact_model 优先：provider 必须跟着模型一起换——模型与 provider
        // 是注册表里成对的路由信息，沿用会话 provider 调别家模型只会
        // 反复 400（无限重试烧钱）。查不到回退会话当前模型
        let provider = match compact_model {
            Some(m) => {
                let registry = self.deps.models.read().unwrap_or_else(|e| e.into_inner());
                registry
                    .resolve_route(&m, agent_config)
                    .map(|(_, provider)| provider)
                    .unwrap_or(session_provider)
            }
            None => session_provider,
        };
        crate::agent::context::schedule_compact(
            &self.context_manager,
            crate::agent::context::BackgroundCompactJob {
                provider,
                cancel: session_cancel,
            },
        )
        .await;
    }

    /// 流式调用 LLM，收集文本回复和工具调用。
    ///
    /// 通过 retry 包装 Provider 调用，失败时自动指数退避重试。
    /// 流式事件被解析为文本增量和工具调用片段，拼接为完整输出。
    async fn generate_model_output(&self, input: &StepInput) -> Result<ModelOutput, AgentError> {
        // provider 从 StepInput 拿（为什么不现查：见其字段注释）；
        // None = 模型未注册，这里报错
        let provider = input.provider.clone().ok_or_else(|| {
            AgentError::ProviderError(format!(
                "模型 '{}' 未注册（无对应 provider 端点）",
                input.model
            ))
        })?;
        // 有序 ContextEntry 只在请求边界投影一次，重试继续借用这份 wire 输入。
        let system = input.context.system_prompt();
        let messages = input.context.provider_messages();
        let tool_defs = input
            .context
            .tool_set()
            .map(crate::agent::tools::AgentToolSet::defs)
            .unwrap_or(&[]);
        // 建立 + 读流：
        // - 建立失败：可重试错误按策略重试；超长错误上抛给 run 层兜底恢复
        // - 流中断且尚无产出：整请求重试（对用户无感）
        // - 流中断但已有产出：不重放，以 StreamInterrupted 上抛——
        //   run 层保全已产出文本、以可恢复错误收尾
        let mut attempt = 0u32;
        let (text_response, thinking_response, thinking_signature, tool_calls, usage) = loop {
            let mut stream = match retry::retry(&self.retry_policy, || {
                // 每次尝试只 clone Arc（provider），上下文按引用传——
                // 重试不该把整份上下文再拷一遍
                let p = provider.clone();
                let system = &system;
                let messages = &messages;
                Box::pin(async move { p.stream_generation(system, messages, tool_defs).await })
            })
            .await
            {
                Ok(s) => s,
                Err(ProviderError::ContextTooLong { message }) => {
                    return Err(AgentError::ContextTooLong(message));
                }
                Err(e) => return Err(AgentError::ProviderError(e.to_string())),
            };

            let mut text_response = String::new();
            let mut thinking_response = String::new();
            let mut thinking_signature = String::new();
            let mut tool_calls: Vec<PendingToolCall> = Vec::new();
            // 工具调用分槽累积：一步可能并发多个调用（deepseek Responses 恒并行，
            // 官方文档明说 parallel_tool_calls 参数被忽略），Begin 开槽、Delta 按 id 找槽
            // 拼参、End 收槽——单槽会在并行流下把前一个调用的参数静默丢弃
            let mut pending_calls: Vec<PendingToolCall> = Vec::new();
            let mut usage: Option<TokenUsage> = None;
            let mut stream_error: Option<ProviderError> = None;

            loop {
                tokio::select! {
                    // 用户 Ctrl+C：立即中断流式（不等流结束）—— 否则 agent 在 await LLM 流期间
                    // 不响应取消，要等整段生成完才停，看起来像"没真正中断"
                    _ = self.cancel.cancelled() => {
                        break;
                    }
                    event_result = stream.next() => {
                        let Some(event_result) = event_result else { break }; // 流结束
                        let event = match event_result {
                            Ok(ev) => ev,
                            // 流中断不再直接失败：记下错误，循环外按「有无产出」
                            // 决定整请求重试（无产出）或保全收尾（有产出）
                            Err(e) => { stream_error = Some(e); break; }
                        };
                        match event {
                            GenerationEvent::TextDelta { text } => {
                                if !text.is_empty() {
                                    text_response.push_str(&text);
                                    let _ = self.deps.event_tx.send(AgentEvent::TextDelta { text });
                                }
                            }
                            GenerationEvent::ToolCallBegin { id, name } => {
                                pending_calls.push(PendingToolCall {
                                    id,
                                    name,
                                    args_json: String::new(),
                                    name_note: None,
                                });
                            }
                            GenerationEvent::ToolCallDelta { id, args_json } => {
                                // id 匹配优先；空 id（个别 provider 不带）兜底拼到最后开的槽
                                let slot = if id.is_empty() {
                                    pending_calls.last_mut()
                                } else {
                                    pending_calls.iter_mut().rev().find(|tc| tc.id == id)
                                };
                                if let Some(tc) = slot {
                                    tc.args_json.push_str(&args_json);
                                }
                            }
                            GenerationEvent::ToolCallEnd { id } => {
                                // 空 id = 全部收口（Chat 协议 finish_reason 语义）；非空按 id 收。
                                // 收出的顺序 = Begin 序，与请求回传顺序一致
                                let mut i = 0;
                                while i < pending_calls.len() {
                                    if id.is_empty() || pending_calls[i].id == id {
                                        tool_calls.push(pending_calls.remove(i));
                                    } else {
                                        i += 1;
                                    }
                                }
                            }
                            GenerationEvent::ThinkingDelta { text } => {
                                // 思考链：全文累积落历史（工具步必须回传，见
                                // message.rs），同时实时广播给 UI 渲染思考块
                                thinking_response.push_str(&text);
                                let _ = self.deps.event_tx.send(AgentEvent::ThinkingDelta { text });
                            }
                            GenerationEvent::ThinkingSignature { signature } => {
                                // 思考签名（Anthropic 系）：累积到本步的思考块上，
                                // 落盘后回传时原样带回
                                thinking_signature.push_str(&signature);
                            }
                            GenerationEvent::Done { usage: u } => { usage = Some(u); break; }
                        }
                    }
                }
            }

            // 收口：残槽（End 事件缺失——流被取消或异常中断时）也计入本步，避免静默丢失
            tool_calls.append(&mut pending_calls);

            let Some(e) = stream_error else {
                break (
                    text_response,
                    thinking_response,
                    thinking_signature,
                    tool_calls,
                    usage,
                );
            };
            // 流中断：已有产出不重放（内容会重复、界面撕裂）——保全后由 run
            // 层落盘收尾；尚无产出按可重试处理，整请求重来（对用户无感）
            if !text_response.is_empty() || !thinking_response.is_empty() {
                return Err(AgentError::StreamInterrupted {
                    text: text_response,
                    thinking: thinking_response,
                });
            }
            if attempt >= self.retry_policy.max_retries {
                return Err(AgentError::StreamError(e.to_string()));
            }
            attempt += 1;
            tracing::warn!(attempt, error = ?e, "流中断且尚无产出，整请求重试");
            tokio::time::sleep(self.retry_policy.backoff(attempt)).await;
        };

        Ok(ModelOutput {
            text_response,
            thinking: thinking_response,
            thinking_signature: (!thinking_signature.is_empty()).then_some(thinking_signature),
            tool_calls,
            usage,
        })
    }

    /// 将 LLM 的回复（文本 + 工具调用）写入会话历史（事件追加 + 内存缓存）。
    async fn persist_assistant_message(&self, output: &ModelOutput) -> Result<(), AgentError> {
        if output.text_response.is_empty()
            && output.thinking.is_empty()
            && output.tool_calls.is_empty()
        {
            return Ok(());
        }

        let mut content_blocks = Vec::new();
        // 思考块放最前：模型输出顺序就是「思考 → 正文/工具调用」，
        // 回传时各协议按此顺序投影（Chat→reasoning_content 字段、Responses→reasoning item）
        if !output.thinking.is_empty() {
            content_blocks.push(ContentBlock::Thinking {
                text: output.thinking.clone(),
                signature: output.thinking_signature.clone(),
            });
        }
        if !output.text_response.is_empty() {
            content_blocks.push(ContentBlock::Text {
                text: output.text_response.clone(),
            });
        }

        for tc in &output.tool_calls {
            content_blocks.push(ContentBlock::ToolUse {
                id: tc.id.clone(),
                name: tc.name.clone(),
                input: crate::agent::tools::args::model_input(&tc.args_json),
            });
        }

        let msg = Message::from_parts(
            MessageSender::new(MessageSender::ASSISTANT),
            MessageKind::Assistant,
            content_blocks,
        );
        self.persist_message(msg).await?;
        Ok(())
    }

    /// 中断补配对：流式输出被取消时，assistant 消息里的 tool_use 可能已经
    /// 落盘，但工具没有执行。给每个未执行的调用补一条「已取消」的错误
    /// tool_result 落盘——Anthropic 系协议要求两者一一配对，缺了下次请求
    /// 直接被端点拒绝（背景见 run() 中断分支的注释）。
    async fn persist_cancelled_tool_results(
        &self,
        tool_calls: &[PendingToolCall],
    ) -> Result<(), AgentError> {
        let content: Vec<ContentBlock> = tool_calls
            .iter()
            .map(|tc| ContentBlock::ToolResult {
                tool_use_id: tc.id.clone(),
                content: vec![ContentBlock::Text {
                    text: "已取消".to_string(),
                }],
                is_error: true,
                artifact: None,
            })
            .collect();
        let msg = Message::from_parts(
            MessageSender::new(MessageSender::TOOL),
            MessageKind::ToolResult,
            content,
        );
        self.persist_message(msg).await?;
        Ok(())
    }

    async fn persist_tool_results(&self, results: Vec<ToolCallOutcome>) -> Result<(), AgentError> {
        // 同一步的全部 tool_result 合并进一条 user 消息（与 assistant 的 tool_use 一一对应相邻）；
        // 工具层 ToolResult（文字 + 图片路径）在此组装成协议层块列表（Text + Image 子块）
        let content: Vec<ContentBlock> = results
            .iter()
            .map(|o| {
                let mut blocks = vec![ContentBlock::Text {
                    text: o.result.content.clone(),
                }];
                blocks.extend(
                    o.result
                        .images
                        .iter()
                        .map(|p| ContentBlock::Image { path: p.clone() }),
                );
                ContentBlock::ToolResult {
                    tool_use_id: o.id.clone(),
                    content: blocks,
                    is_error: o.result.is_error(),
                    artifact: o.result.artifact.clone(),
                }
            })
            .collect();
        {
            let msg = Message::from_parts(
                MessageSender::new(MessageSender::TOOL),
                MessageKind::ToolResult,
                content,
            );
            self.persist_message(msg).await?;
        }
        // 每个结果发事件：summary 是工具给的界面摘要（客户端只管画），
        // result_summary 是截断的内容（16KB 上限覆盖 apply_patch 的完整 diff；
        // 恢复会话时 UI 侧另从持久化消息取全量）
        for o in results {
            let _ = self.deps.event_tx.send(AgentEvent::ToolCallEnd {
                id: o.id,
                result_summary: tool_result_event_summary(&o.result),
                summary: o.summary,
                is_error: o.result.is_error(),
            });
        }
        Ok(())
    }

    /// 落定公共段（完成/取消/失败共用）：RunEnded 落库 → 一次锁内销账 +
    /// 置终态 → 广播 → stats 计数。差异由三个包装表达，这里只有一份流程
    async fn settle_run(
        &self,
        run: RunEnded,
        state: AgentRunState,
        event: AgentEvent,
        record: fn(&crate::agent::stats::AgentStats),
    ) {
        if let Err(error) = self.persist(HistoryWrite::RunEnded { run }) {
            tracing::warn!(%error, "RunEnded 写入失败");
        }
        {
            // 一次锁内双操作，不留中间态窗口
            let mut rt = self.runtime.lock().await;
            rt.finish_request();
            rt.set_state(state);
        }
        let _ = self.deps.event_tx.send(event);
        record(&self.deps.stats);
    }

    /// 落定（完成/取消共用）：广播 RunSettled + 计数。
    /// 终止判定路径已把「队列判空 + 置 Settled」放在同一把锁内完成
    ///（见 loop 末尾），这里的置位是幂等的第二道；取消路径没有队列
    /// 判定，靠这里的置位收尾
    async fn finish_completed(&self, outcome: RunOutcome) {
        self.settle_run(
            RunEnded {
                outcome,
                error: None,
                at: crate::util::now_iso(),
            },
            AgentRunState::Settled,
            AgentEvent::RunSettled,
            match outcome {
                RunOutcome::Cancelled => crate::agent::stats::AgentStats::record_cancelled,
                _ => crate::agent::stats::AgentStats::record_completed,
            },
        )
        .await;
    }

    /// 单条消息的聚合预算：所有可落盘结果加总不超过 20 万字符。
    /// 超出项改为短预览 + 全文路径；豁免工具和短结果保留正文。
    const BATCH_RESULT_BUDGET: usize = 200_000;

    async fn enforce_batch_budget(
        mut results: Vec<ToolCallOutcome>,
        session_id: &str,
        spillable: &[bool],
    ) -> Vec<ToolCallOutcome> {
        let lengths = results
            .iter()
            .map(|outcome| outcome.result.content.chars().count())
            .collect::<Vec<_>>();
        let plan = batch_spill_plan(&lengths, spillable, Self::BATCH_RESULT_BUDGET);
        for (outcome, preview) in results.iter_mut().zip(plan) {
            if let Some(preview_chars) = preview {
                outcome
                    .result
                    .spill_with_preview(session_id, preview_chars)
                    .await;
            }
        }
        results
    }

    /// 按 tool_use 顺序重排工具执行结果（Anthropic 协议：tool_result 必须与 tool_use 同序）。
    /// execute_tools 并发执行（buffer_unordered）返回完成序，此处按调用序（tool_calls）回正。
    /// 个别缺失的结果（异常路径）追加在尾部，不丢弃。
    fn reorder_tool_results(
        mut results: Vec<ToolCallOutcome>,
        tool_calls: &[PendingToolCall],
    ) -> Vec<ToolCallOutcome> {
        let mut by_id: HashMap<String, ToolCallOutcome> =
            results.drain(..).map(|o| (o.id.clone(), o)).collect();
        let mut ordered: Vec<ToolCallOutcome> = tool_calls
            .iter()
            .filter_map(|tc| by_id.remove(&tc.id))
            .collect();
        ordered.extend(by_id.into_values());
        ordered
    }

    /// 投递排队的输入（待投递队列的消费点）：每条走正常 user 消息路径
    ///（写日志 + 进消息窗口），**逐条销账**（InputClaimed）并广播。
    /// 逐条而不是批量：批量销账在中途崩溃时整批都算「未销」，重启重投，
    /// 已写日志的那条会重复出现一次。广播与手动取回（Session::dequeue_input）
    /// 一致：客户端据此清掉排队区
    async fn persist_queued_inputs(
        &self,
        inputs: Vec<crate::agent::runtime::PendingMessage>,
    ) -> Result<(), AgentError> {
        for input in inputs {
            let crate::agent::runtime::PendingMessage {
                id,
                message,
                source,
                ..
            } = input;
            // 入队时消息已构造完整（含多模态附件块）——投递直接写入消息历史
            self.persist_message(message).await?;
            // 写日志之后再销账：中途崩溃时未销的重投、已销的不重投
            (self.deps.input_persist_fn)(InputCommand::Claim {
                ids: vec![id.clone()],
            })
            .map_err(AgentError::EventLog)?;
            let _ = self
                .deps
                .event_tx
                .send(AgentEvent::InputClaimed { id, source });
        }
        Ok(())
    }

    /// 备选模型的 StepInput（容灾切备用）。无备选、备选未注册、或当前
    /// 已是备选时返回 None——同一份组装产物复用，不重新组装
    async fn fallback_input(&self, input: &StepInput, turn_model: &TurnModel) -> Option<StepInput> {
        let fb_model = turn_model.agent_config.fallback_model.clone()?;
        if fb_model == input.model {
            return None;
        }
        let (model, provider) = {
            let registry = self.deps.models.read().unwrap_or_else(|e| e.into_inner());
            registry
                .resolve_route(&fb_model, &turn_model.agent_config)
                .ok()?
        };
        Some(StepInput {
            model,
            provider: Some(provider),
            context: input.context.clone(),
        })
    }

    /// 超窗恢复：填账 → 就地压缩。重发由调用方做——
    /// 压缩改变的是管理器的内存上下文，必须重新组装（旧组装产物已超长）。
    /// 返回是否完成；未完成时调用方走普通失败路径，不做重发
    async fn recover_context_overflow(&self, input: &StepInput) -> bool {
        let Some(provider) = input.provider.clone() else {
            return false;
        };
        // 填账：provider 报告超长说明真实用量已到边际，把账填满到窗口上限——
        // 压缩后的重新组装在 hard 线预判里据此正确判断
        self.context_manager.lock().await.usage_fill_to_max();
        let persist = self.deps.persist_fn.clone();
        match self
            .context_manager
            .lock()
            .await
            .compact(provider.as_ref(), &persist, None)
            .await
        {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!(error = %e, "超窗恢复的压缩失败，放弃重发");
                false
            }
        }
    }

    /// 失败落定：广播 Error + 计数；错误原样返回（调用点统一写
    /// return Err(self.settle_failed(e).await)，错误文案直达调用方）
    async fn settle_failed(&self, err: AgentError) -> AgentError {
        self.settle_run(
            RunEnded {
                outcome: RunOutcome::Failed,
                error: Some(err.to_string()),
                at: crate::util::now_iso(),
            },
            AgentRunState::Error,
            AgentEvent::Error {
                message: err.to_string(),
            },
            crate::agent::stats::AgentStats::record_error,
        )
        .await;
        err
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// panic 隔离的提取器：&str 与 String 两种 payload 都还原为可读文案
    #[test]
    fn panic_message_reads_both_payloads() {
        let p = std::panic::catch_unwind(|| panic!("boom")).unwrap_err();
        let p2 = std::panic::catch_unwind(|| panic!("{}", String::from("owned"))).unwrap_err();
        assert_eq!(panic_message(&p), "boom");
        assert_eq!(panic_message(&p2), "owned");
    }

    #[test]
    fn batch_spill_plan_accounts_for_shrunk_previews() {
        assert_eq!(
            batch_spill_plan(&[150_000, 100_000, 1_000], &[true, true, true], 200_000),
            vec![None, Some(2_000), None]
        );
        assert_eq!(
            batch_spill_plan(&[199_000, 5_000], &[true, true], 200_000),
            vec![None, Some(1_000)]
        );
        assert_eq!(
            batch_spill_plan(&[150_000, 100_000], &[true, false], 200_000),
            vec![None, None]
        );
    }

    #[test]
    fn malformed_tool_calls_only_include_incomplete_or_non_object_arguments() {
        let call = |name: &str, args_json: &str| PendingToolCall {
            id: name.into(),
            name: name.into(),
            args_json: args_json.into(),
            name_note: None,
        };
        let calls = vec![
            call("valid", r#"{"path":"a.rs"}"#),
            call("empty", ""),
            call("truncated", r#"{"path":"#),
            call("array", "[1,2]"),
        ];

        let malformed = malformed_tool_calls(&calls);

        assert_eq!(malformed.len(), 2, "{malformed:?}");
        assert!(malformed[0].starts_with("truncated:"));
        assert!(malformed[1].starts_with("array: 参数不是 JSON 对象"));
    }

    #[test]
    fn tool_result_event_includes_artifact_reference() {
        let mut result = ToolResult::ok("preview");
        result.artifact = Some(wem_protocol::message::ToolArtifactRef {
            path: "/tmp/tool-result.txt".into(),
            original_bytes: 42_000,
        });

        let summary = tool_result_event_summary(&result);

        assert!(summary.contains("preview"));
        assert!(summary.contains("/tmp/tool-result.txt"));
        assert!(summary.contains("42000 bytes"));
    }
}
