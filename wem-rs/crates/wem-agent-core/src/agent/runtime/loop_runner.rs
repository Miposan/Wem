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
//!   │ 3. tool_runner.run()                 │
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
//! - 压缩触发：真实 usage 校准后 / 组装出口估算越过压缩线 → 后台压缩，
//!   下个 step 边界无感替换；provider 报超窗 → 填账 + 就地压缩 + 重发一次
//! - 容灾：主模型重试耗尽且配了备选 → 切备选重试一次（每轮至多一次）
//! - Stop hook：模型想结束时闸门（block = 强制继续；连续拒绝 3 次放行）
//! - send_to_main 提醒：子 agent 想结束但没交报告 → 注入提醒（最多 3 次；
//!   在等后台任务时放行，完成通知会唤醒它继续）
//! ```
//!
//! 工具执行：循环只经 ToolRunner 交一批调用、拿回每条一个结果；并行、串行、
//! 审批、审计都在执行门（tool_gate）里，循环不认识工具本体。

use std::sync::Arc;

use futures::StreamExt;
use tokio::sync::Mutex;

use crate::agent::context::{
    AssembleRequest, ContextManager, ProviderInput, effective_context_budget,
};
use crate::agent::events::{AgentUpdate, LoopPhase, tool_call_end_summary};
use crate::agent::ledger::{MessageSender, RunEnded, RunOutcome};
use crate::agent::runtime::AgentKind;

use crate::agent::ledger::LedgerMessage;
use crate::agent::ledger::{HistoryWrite, InputCommand};
use crate::agent::runtime::AgentRunState;
use crate::provider::retry::{self, RetryPolicy};
use crate::provider::{GenerationEvent, ProviderError};
use crate::vocabulary::ContentBlock;
use crate::vocabulary::{Usage, has_any};

use super::agent::RuntimeDeps;
use super::error::{AgentError, panic_message};
use super::tool_batch::{
    PendingToolCall, call_names, canonicalize_tool_names, enforce_batch_budget,
    malformed_tool_calls, reorder_tool_results,
};
use super::tool_gate::{ToolCallOutcome, ToolRunner};

/// 连续失败保护阈值：连续 N 步工具调用全部失败 → 终止循环（防模型死循环烧 token）
const MAX_CONSECUTIVE_TOOL_FAILURES: u32 = 4;

/// Stop hook 连续拒绝上限：超过则强制放行（闸门有效，但不把会话锁死）
const MAX_STOP_DENIALS: u32 = 3;

/// 子 agent 忘记调 send_to_main 的提醒上限：模型不配合时继续注入只会烧 token
const MAX_SEND_TO_MAIN_NUDGES: u32 = 3;

/// 连续收到结构不完整工具调用的提醒上限：整批丢弃后让模型重试；
/// 连续失败时停止本轮，避免反复消耗 token。
const MAX_INVALID_TOOL_CALL_NUDGES: u32 = 3;

/// 一次模型调用的完整输入（step 级定格快照）。
/// 装本 Turn 已解析的 Provider 与本 Step 的上下文。工作目录仍由执行侧从
/// runtime 现取；工具集合随上下文冻结，声明与执行共用同一份
struct StepInput {
    // 怎么调（本步定格）
    model: String,
    /// 本 Turn 解析出的 Provider；None = 模型未注册
    provider: Option<Arc<dyn crate::provider::Provider>>,

    /// 给模型什么：ContextManager 的组装产物整体收进来（system + messages
    /// + 工具声明面）。不拆成散件——上下文是一件事，拆分等于重复一遍组装
    context: crate::agent::context::ModelContext,
}

/// 一个 Turn 固定的模型路由与生成配置。Turn 内的所有 Step 共用；
/// 外部修改会话模型或思考档位只影响下一个 Turn。
struct TurnModel {
    model: String,
    provider: Option<Arc<dyn crate::provider::Provider>>,
    context_budget: u32,
    agent_config: crate::agent::runtime::config::AgentConfig,
}

/// LLM 单次响应的解析结果
struct ModelOutput {
    text_response: String,              // LLM 的文本回复
    thinking: String, // 思考链全文（工具步必须回传，见 vocabulary::content 的头注释）
    thinking_signature: Option<String>, // 思考签名（Anthropic 系；落盘后原样回传）
    tool_calls: Vec<PendingToolCall>, // LLM 请求的工具调用列表
    usage: Option<Usage>, // 本次调用的 token 用量（供状态栏显示）
}

/// 一次消息的循环执行体：每条消息新建实例，跑完即弃（上层 spawn 后自生自灭）。
/// 跨步延续的状态（计量、审批等待、消息历史）不住在实例里，
/// 住在下面各字段指向的共享容器里——实例无状态，随手扔。
pub struct AgentLoop {
    /// 业务作用域的关联键（消息历史寻址；上层句柄不进来——运行期只需要 id）
    scope_id: String,
    /// 本 loop 属于哪个 agent（None = 主 agent；子 agent 写日志与广播都带它）
    pub(crate) agent_id: Option<String>,
    /// 共享执行依赖（models/tools/context_limits/execution/hooks/stats/
    /// sink/persist_fn/input_persist_fn/history）——与 AgentRuntime 的
    /// deps 同源，组装点（prepare_run_locked）一次传入
    pub(crate) deps: RuntimeDeps,
    /// 工具执行出口：权限、并发、审批、审计全在实现里，循环只交活拿结果
    tool_runner: Arc<dyn ToolRunner>,
    /// 上下文管理器（组装/压缩/计量；会话级，跨 loop 存活，窗口上限从 snapshot 拿）
    pub(crate) context_manager: Arc<Mutex<ContextManager>>,
    retry_policy: RetryPolicy,
    /// 当前轮的取消令牌（runtime 轮级令牌的 clone；deliver 起每一轮都会换
    /// 新令牌——一次性信号，不换则上一轮 abort 的旧令牌会让本轮起步即退出）
    pub(crate) cancel: tokio_util::sync::CancellationToken,
    /// 会话运行时状态（审批等待 / 请求去重；会话级）
    pub(crate) runtime: Arc<Mutex<crate::agent::runtime::AgentRuntime>>,
}

/// 一轮里跨步骤累计的状态。都是「连续或累计到第几次」的保护，放在一处，
/// 免得在循环体里散成六个变量
struct LoopState {
    step: u32,
    /// 连续几步的工具调用全部失败
    consecutive_failures: u32,
    /// Stop hook 连续拒绝了几次
    stop_denials: u32,
    /// 催子 agent 回报过几次
    send_to_main_nudges: u32,
    /// 模型连续几次返回不完整的工具调用
    invalid_calls: u32,
    /// 本轮是否已切过备选模型，只切一次
    fallback_tried: bool,
    /// 本轮已用的 token
    budget_used: u64,
    /// 单轮 token 上限，None 表示不限
    budget: Option<u64>,
}

impl LoopState {
    fn new(budget: Option<u64>) -> Self {
        Self {
            step: 0,
            consecutive_failures: 0,
            stop_denials: 0,
            send_to_main_nudges: 0,
            invalid_calls: 0,
            fallback_tried: false,
            budget_used: 0,
            budget,
        }
    }
}

impl AgentLoop {
    fn persist(&self, write: HistoryWrite) -> Result<(), AgentError> {
        (self.deps.persist_fn)(write).map_err(AgentError::EventLog)
    }

    async fn persist_message(&self, message: LedgerMessage) -> Result<(), AgentError> {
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
            match registry.resolve_route(
                &requested,
                agent_config.temperature,
                agent_config.thinking.as_deref(),
            ) {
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

    /// 依赖单包直传（RuntimeDeps 与 AgentRuntime 的 deps 同源）。本实例
    /// 特有的是身份（scope_id/agent_id）、轮级令牌、agent 级的上下文
    /// 管理器、执行门（ToolRunner）与 runtime 句柄
    pub(crate) fn new(
        scope_id: String,
        agent_id: Option<String>,
        deps: RuntimeDeps,
        cancel: tokio_util::sync::CancellationToken,
        context_manager: Arc<Mutex<ContextManager>>,
        tool_runner: Arc<dyn ToolRunner>,
        runtime: Arc<Mutex<crate::agent::runtime::AgentRuntime>>,
    ) -> Self {
        Self {
            scope_id,
            agent_id,
            deps,
            tool_runner,
            context_manager,
            retry_policy: RetryPolicy::default(),
            cancel,
            runtime,
        }
    }

    /// 阶段推进器：把循环从当前阶段推进到下一个阶段。
    /// 过守卫（LoopPhase::can_advance_to 查合法转移图，拦跳步）→ 广播 PhaseChanged
    /// 给客户端（UI 的过程显示）→ 更新 current。非法转移返回错误，
    /// 调用点的 ? 会打断整个 run。
    /// phase 是 run() 的局部变量（不是 self 字段）：生命周期跟着一次 run 走。
    /// 没有订阅者时事件尽力送达即可（发不出去由出口自行丢弃）。
    async fn advance_phase(
        &self,
        current: &mut LoopPhase,
        next: LoopPhase,
    ) -> Result<(), AgentError> {
        if current.can_advance_to(next) {
            self.deps
                .sink
                .emit(AgentUpdate::PhaseChanged { phase: next })
                .await;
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
    /// 输入已由调用方入队（AgentRuntime::deliver 写待投递队列），循环从队列接管：
    /// 进入不限步数的循环（靠模型不再调用工具结束）——准备输入 → 调用 LLM →
    /// 执行工具 → 如果有工具调用则继续循环，否则完成。
    /// panic 隔离在此收口：循环或工具里未捕获的 panic 转成普通失败
    ///（错误事件 + 落定 + 状态回退），会话不再悬挂在 Running。
    pub async fn run(&self) -> Result<(), AgentError> {
        let started = std::time::Instant::now();
        let inner = std::panic::AssertUnwindSafe(self.run_inner());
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
            session = %self.scope_id,
            agent = %self.agent_id.as_deref().unwrap_or("main"),
            elapsed_ms = started.elapsed().as_millis() as u64,
            ok = result.is_ok(),
            "loop end"
        );
        result
    }

    /// 循环本体，在 run 的隔离外壳之内。出错一律交给这里收口：切到失败阶段、落定、
    /// 把会话状态退回去。循环内部不再各写一遍，也就没有哪条失败路径会漏掉收口
    async fn run_inner(&self) -> Result<(), AgentError> {
        tracing::info!(
            session = %self.scope_id,
            agent = %self.agent_id.as_deref().unwrap_or("main"),
            "loop start"
        );
        let mut phase = LoopPhase::Initializing;
        if let Err(error) = self.run_steps(&mut phase).await {
            self.advance_phase(&mut phase, LoopPhase::Failed).await?;
            return Err(self.settle_failed(error).await);
        }
        Ok(())
    }

    /// 起步，然后一步一步推进到这一轮结束。正常结束（完成、取消）在循环里落定后
    /// 返回 Ok，出错抛给 run_inner
    async fn run_steps(&self, phase: &mut LoopPhase) -> Result<(), AgentError> {
        // 先取走排队里的输入（空闲起轮时积压的、竞态窗口里入队的），先于任何新输入
        // 落位，保持「排队的在前、新说的在后」。用户输入只有队列这一条入口：
        // deliver 入队，这里与每个 step 边界取走、落账、进上下文
        let drained = { self.runtime.lock().await.claim_next_step() };
        self.persist_queued_inputs(drained).await?;
        self.runtime.lock().await.set_state(AgentRunState::Running);
        let mut turn = self.resolve_turn_model().await;
        self.advance_phase(phase, LoopPhase::PreparingStep).await?;
        self.step_loop(phase, &mut turn).await
    }

    /// 每一步：取走运行中新到的输入，组装上下文，让模型输出，再按输出执行工具或
    /// 收尾。不限步数，靠「模型不再调用工具」结束；几条连续出错的保护记在 LoopState
    async fn step_loop(
        &self,
        phase: &mut LoopPhase,
        turn: &mut TurnModel,
    ) -> Result<(), AgentError> {
        let mut state = LoopState::new(self.runtime.lock().await.config.budget_tokens);
        loop {
            if self.cancel.is_cancelled() {
                return self.finish_cancelled(phase).await;
            }

            // 运行中、审批挂起期间入队的即时纠正，在这个安全点并入本轮输入
            let steered = { self.runtime.lock().await.claim_next_step() };
            self.persist_queued_inputs(steered).await?;

            let input = self.prepare_step(turn).await?;
            // 请求发出前先广播一次占用估算：发消息后头栏立刻反映本步组装后的占用，
            // 不必等整步完成
            self.broadcast_usage(None).await;
            // 圈数不设上限（上限只来自 token 预算），界面只显示当前第几圈
            self.deps
                .sink
                .emit(AgentUpdate::StepProgress { step: state.step })
                .await;
            state.step += 1;
            self.deps.stats.record_step();

            self.advance_phase(phase, LoopPhase::GeneratingModel)
                .await?;
            let mut output = self
                .generate_with_recovery(&input, turn, &mut state)
                .await?;

            canonicalize_tool_names(&mut output.tool_calls, input.context.tool_set());
            let malformed = malformed_tool_calls(&output.tool_calls);
            if !malformed.is_empty() {
                // 一个批次里只要有一个结构坏调用，就整批不执行：合法调用可能已经改了
                // 工作区，重试整批会造成重复副作用
                output.tool_calls.clear();
            }
            self.persist_assistant_message(&output).await?;

            // 流式被中断就不再执行工具。assistant 可能已带 tool_use 落盘，补落
            // 「已取消」的结果，守住调用与结果的配对
            if self.cancel.is_cancelled() {
                if !output.tool_calls.is_empty() {
                    self.persist_cancelled_tool_results(&output.tool_calls)
                        .await?;
                }
                return self.finish_cancelled(phase).await;
            }

            self.account_usage(&output, &input, turn, &mut state)
                .await?;

            if !malformed.is_empty() {
                self.reject_malformed_calls(&malformed, &mut state).await?;
                continue;
            }
            state.invalid_calls = 0;

            if output.tool_calls.is_empty() {
                if self.try_to_finish(phase, turn, &mut state).await? {
                    return Ok(());
                }
                continue;
            }

            self.advance_phase(phase, LoopPhase::ExecutingTools).await?;
            self.run_tool_calls(&output, &input, &mut state).await?;
            // 循环边界信号，hook 与扩展消费，界面忽略
            self.deps.sink.emit(AgentUpdate::LoopEnd).await;
            self.advance_phase(phase, LoopPhase::PreparingStep).await?;
        }
    }

    async fn finish_cancelled(&self, phase: &mut LoopPhase) -> Result<(), AgentError> {
        self.advance_phase(phase, LoopPhase::Cancelled).await?;
        self.finish_completed(RunOutcome::Cancelled).await;
        Ok(())
    }

    /// 拿到这一步的模型输出，连同三条兜底：超窗就压缩后重发一次；断流先保住已生成
    /// 的内容再收尾；主模型失败且配了备选，切备选重试一次
    async fn generate_with_recovery(
        &self,
        input: &StepInput,
        turn: &TurnModel,
        state: &mut LoopState,
    ) -> Result<ModelOutput, AgentError> {
        let first = match self.generate_model_output(input).await {
            Ok(output) => return Ok(output),
            Err(error) => error,
        };
        match first {
            AgentError::ContextTooLong(message) => {
                tracing::warn!(%message, "上下文超长：填账 + 就地压缩后重发一次");
                // 没有可用的 provider 就压不成：按普通失败路径上抛
                let recovered = match input.provider.as_ref() {
                    Some(provider) => {
                        self.deps
                            .transform
                            .recover_overflow(&self.context_manager, provider)
                            .await
                    }
                    None => false,
                };
                if !recovered {
                    return Err(AgentError::ContextTooLong(message));
                }
                // 旧的组装产物已超长，必须重新组装
                let retry_input = self.prepare_step(turn).await?;
                self.broadcast_usage(None).await;
                self.generate_model_output(&retry_input).await
            }
            AgentError::StreamInterrupted { text, thinking } => {
                // 已生成的内容落盘保住，本轮以可恢复错误收尾：用户回「继续」即可接续。
                // 不自动重放，内容会重复
                self.persist_interrupted_output(text, thinking).await?;
                Err(AgentError::ProviderError(
                    "网络中断：本次已生成的内容已保留，回复「继续」可接续".to_string(),
                ))
            }
            error if !state.fallback_tried => match self.fallback_input(input, turn).await {
                Some(retry_input) => {
                    state.fallback_tried = true;
                    tracing::warn!(error = %error, fallback = %retry_input.model, "主模型失败，切备选模型重试");
                    self.deps
                        .sink
                        .emit(AgentUpdate::SystemNotice {
                            text: format!(
                                "主模型调用失败（{error}），已切换备选模型 {} 重试",
                                retry_input.model
                            ),
                        })
                        .await;
                    self.generate_model_output(&retry_input).await
                }
                None => Err(error),
            },
            error => Err(error),
        }
    }

    /// 断流保全：把已经生成的内容落成一条 assistant 消息。思考的签名随流断开没拿到，
    /// 按无签名落盘，回传时走空签名形态
    async fn persist_interrupted_output(
        &self,
        text: String,
        thinking: String,
    ) -> Result<(), AgentError> {
        let mut content_blocks = Vec::new();
        if !thinking.is_empty() {
            content_blocks.push(ContentBlock::Thinking {
                text: thinking,
                signature: None,
            });
        }
        if !text.is_empty() {
            content_blocks.push(ContentBlock::Text { text });
        }
        let message = LedgerMessage::assistant_blocks(
            MessageSender::new(MessageSender::ASSISTANT),
            content_blocks,
        );
        self.persist_message(message).await
    }

    /// 记这一步的用量。有服务商回报就拿它校准估算、计入统计与预算；占用照样广播，
    /// 取自估算值，否则新会话第一步在界面上永远看不到占用
    async fn account_usage(
        &self,
        output: &ModelOutput,
        input: &StepInput,
        turn: &TurnModel,
        state: &mut LoopState,
    ) -> Result<(), AgentError> {
        let reported = output.usage.as_ref().copied().filter(has_any);
        if let Some(usage) = reported {
            self.context_manager.lock().await.calibrate(usage);
            self.deps
                .stats
                .record_tokens(usage.input_tokens as u64, usage.output_tokens as u64);
        }
        state.budget_used += reported.map_or(0, |u| (u.input_tokens + u.output_tokens) as u64);
        if let Some(cap) = state.budget
            && state.budget_used > cap
        {
            return Err(AgentError::ProviderError(format!(
                "已到单次 Run token 预算上限（{cap}）：本轮暂停。调大 wem.json 的 budget_tokens 或开新会话"
            )));
        }
        self.broadcast_usage(reported).await;
        // 用量刚校准完最准：过了压缩线就在下一个 step 边界应用
        self.deps
            .transform
            .schedule(&self.context_manager, &input.provider, &turn.agent_config)
            .await;
        Ok(())
    }

    /// 一批里有结构坏掉的调用：整批已丢弃，请模型重发。连续太多次就终止
    async fn reject_malformed_calls(
        &self,
        malformed: &[String],
        state: &mut LoopState,
    ) -> Result<(), AgentError> {
        state.invalid_calls += 1;
        if state.invalid_calls >= MAX_INVALID_TOOL_CALL_NUDGES {
            return Err(AgentError::ProviderError(format!(
                "模型连续 {} 次返回不完整的工具调用，最后错误：{}",
                MAX_INVALID_TOOL_CALL_NUDGES,
                malformed.join("；")
            )));
        }
        let notice = LedgerMessage::notice(
            MessageSender::new("runtime-nudge"),
            self.deps
                .prompt
                .tool_calls_incomplete(&malformed.join("；")),
        );
        self.persist_message(notice).await?;
        self.deps
            .sink
            .emit(AgentUpdate::SystemNotice {
                text: "工具参数不完整，已丢弃本批调用并请求模型重试".to_string(),
            })
            .await;
        Ok(())
    }

    /// 模型没有再调用工具，看这一轮能不能结束。三件事会让它继续跑：子 agent 还没
    /// 回报、Stop hook 不让停、结束前又排进了新输入。返回 true 表示已经按「完成」落定
    async fn try_to_finish(
        &self,
        phase: &mut LoopPhase,
        turn: &mut TurnModel,
        state: &mut LoopState,
    ) -> Result<bool, AgentError> {
        if self.needs_report_nudge(state).await? {
            return Ok(false);
        }
        if self.stop_hook_blocks(state).await? {
            return Ok(false);
        }
        // 判空与落定必须在同一把锁内：先判空、后落定之间进来的 steer 没有人再取
        let leftover = {
            let mut runtime = self.runtime.lock().await;
            let leftover = runtime.drain_pending();
            if leftover.is_empty() {
                runtime.finish_request();
                runtime.set_state(AgentRunState::Settled);
            }
            leftover
        };
        if !leftover.is_empty() {
            self.persist_queued_inputs(leftover).await?;
            // 新输入可能换了模型：路由与切备选的机会都重新算
            *turn = self.resolve_turn_model().await;
            state.fallback_tried = false;
            return Ok(false);
        }
        self.advance_phase(phase, LoopPhase::Completed).await?;
        self.finish_completed(RunOutcome::Completed).await;
        Ok(true)
    }

    /// 子 agent 结束前必须回报，没回报就催一次并继续。等后台任务时允许先结束，
    /// 完成通知会把它唤醒。催有上限：模型坚持不回报时放行并留痕，比一轮轮空转划算
    async fn needs_report_nudge(&self, state: &mut LoopState) -> Result<bool, AgentError> {
        if self.agent_id.is_none() || state.send_to_main_nudges >= MAX_SEND_TO_MAIN_NUDGES {
            return Ok(false);
        }
        if self.runtime.lock().await.sent_to_main_this_run()
            || self.has_running_background_tasks().await
        {
            return Ok(false);
        }
        state.send_to_main_nudges += 1;
        // 发送者用专属名而不是 system：投影层按「Notice 且非 system」隐藏机器催促，
        // 它是对模型的私话，不进对话流
        let nudge = LedgerMessage::notice(
            MessageSender::new("runtime-nudge"),
            self.deps.prompt.nudge_stalled(),
        );
        self.persist_message(nudge).await?;
        Ok(true)
    }

    /// Stop hook 是「测试不过不许停」的闸门：拒绝就带着理由继续。连续拒绝到上限后
    /// 放行并广播，闸门有效但不把会话锁死
    async fn stop_hook_blocks(&self, state: &mut LoopState) -> Result<bool, AgentError> {
        let hooks = self
            .deps
            .hooks
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if !hooks.has_hooks_for(crate::agent::hook::HookEvent::Stop) {
            return Ok(false);
        }
        let cwd = {
            let runtime = self.runtime.lock().await;
            runtime.config.working_dir.to_string_lossy().into_owned()
        };
        let payload = serde_json::json!({
            "event": "stop",
            "session_id": self.scope_id,
            "cwd": cwd,
        });
        let outcome = hooks
            .run(crate::agent::hook::HookEvent::Stop, None, &payload)
            .await;
        if let crate::agent::hook::HookDecision::Block(reason) = outcome.decision {
            state.stop_denials += 1;
            if state.stop_denials <= MAX_STOP_DENIALS {
                let text = self.deps.prompt.stop_hook_block(&reason);
                self.persist_message(LedgerMessage::user(text)).await?;
                return Ok(true);
            }
            self.deps
                .sink
                .emit(AgentUpdate::SystemNotice {
                    text: format!("Stop hook 连续拒绝 {MAX_STOP_DENIALS} 次，强制结束"),
                })
                .await;
        }
        Ok(false)
    }

    /// 执行这一步的工具调用，按调用顺序排好，记统计并落账。连续几步全部失败时
    /// 先把失败结果落库再终止，模型能看到为什么失败
    async fn run_tool_calls(
        &self,
        output: &ModelOutput,
        input: &StepInput,
        state: &mut LoopState,
    ) -> Result<(), AgentError> {
        let tool_set = input
            .context
            .tool_set()
            .expect("ModelContext 必须包含 ToolSet");
        let results = self
            .tool_runner
            .run(&output.tool_calls, &self.scope_id, tool_set)
            .await;
        // 并发执行的结果按完成先后返回；协议要求结果按调用的原始顺序排列
        let results = reorder_tool_results(results, &output.tool_calls);
        // 正文已经是本会话落盘产物的结果不能再落盘（见 ToolResult::from_artifact），
        // 其余结果加起来超出预算时落盘
        let spillable: Vec<bool> = results.iter().map(|o| !o.result.from_artifact).collect();
        let context_budget = self.context_manager.lock().await.context_budget();
        let names = call_names(&results, &output.tool_calls);
        let results = enforce_batch_budget(
            results,
            self.deps.artifact_store.as_ref(),
            &spillable,
            context_budget,
        )
        .await;
        let stats: Vec<(&str, bool)> = results
            .iter()
            .zip(&names)
            .map(|(outcome, name)| (*name, outcome.result.is_error()))
            .collect();
        self.deps.stats.record_tools(&stats);

        // 连续失败保护只数 Fault，也就是工具没干成。权限拒绝是正常把关，命令失败
        // 这类结果不好模型会据此换招，都不该被误杀
        let all_failed = !results.is_empty() && results.iter().all(|o| o.result.outcome.is_fault());
        state.consecutive_failures = if all_failed {
            state.consecutive_failures + 1
        } else {
            0
        };
        if state.consecutive_failures >= MAX_CONSECUTIVE_TOOL_FAILURES {
            self.persist_tool_results(results).await?;
            return Err(AgentError::ProviderError(format!(
                "已停止：连续 {} 步工具调用全部失败（模型可能陷入错误循环）",
                MAX_CONSECUTIVE_TOOL_FAILURES
            )));
        }
        self.persist_tool_results(results).await
    }

    /// 准备一步 LLM 调用的输入。上下文怎么组装、超限怎么压、token 怎么
    /// 计量，全部委托 ContextManager（见 context 模块）；这里只做两件事：
    /// 按模型名查 provider、把组装产物转成 StepInput。
    async fn prepare_step(&self, turn_model: &TurnModel) -> Result<StepInput, AgentError> {
        let agent_config = turn_model.agent_config.clone();
        let enabled_sources = {
            let runtime = self.runtime.lock().await;
            runtime.config.enabled_sources.clone()
        };
        let mut assemble_config = agent_config;
        // 模型路由和生成参数按 Turn 冻结；工具披露面是每 Step 重新解析的
        // 运行能力，source_set_enabled 后下一 Step 立即生效。
        assemble_config.enabled_sources = enabled_sources;
        // 用户上下文归 ContextManager（环境层），不挂 AgentRuntime
        let user_context = self.context_manager.lock().await.user_context().clone();
        let model = turn_model.model.clone();
        let provider = turn_model.provider.clone();
        // 上下文窗口上限按当前模型重设（优先用模型声明，没有则全局默认）
        self.context_manager
            .lock()
            .await
            .set_context_budget(turn_model.context_budget);

        // 工具面由业务装配：每步按最新注册表重算（MCP 来源在线增减、来源开关
        // 都只在下一次解析生效），内核只认这份名单
        let tool_names = self.deps.surface.names(
            if self.agent_id.is_some() {
                crate::agent::runtime::AgentKind::Sub
            } else {
                crate::agent::runtime::AgentKind::Main
            },
            &assemble_config.allowed_tools,
            &self.deps.tools,
        );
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
                tool_names,
                provider: provider.clone(),
                persist: self.deps.persist_fn.clone(),
            })
            .await
            .map_err(AgentError::EventLog)?;

        // 压缩压不动（达 compact_max_retries）：警告一次，此后不再自动触发
        if let Some(notice) = self
            .deps
            .transform
            .take_stalled_notice(&self.context_manager)
            .await
        {
            self.deps
                .sink
                .emit(AgentUpdate::SystemNotice { text: notice })
                .await;
        }
        // 触发点 2（assemble 出口估算）：冷启动首步没有真实 usage 时的兜底信号
        self.deps
            .transform
            .schedule(&self.context_manager, &provider, &turn_model.agent_config)
            .await;

        Ok(StepInput {
            model,
            provider,
            // 上下文（组装器产物整体透传）
            context: assembled,
        })
    }

    /// 广播上下文占用（估算 + 校准后的唯一真数，口径只有一处）。两个调用点：
    /// 请求发出前（让占用立刻跟上本步组装后的样子）与本步完成后。reported 是
    /// 服务商对刚完成那次请求的回报：请求发出前没有回报；服务商没给用量的也
    /// 不算回报——一份全 0 的「回报」会把界面上一次的真实数字冲掉
    async fn broadcast_usage(&self, reported: Option<Usage>) {
        let snap = self.context_manager.lock().await.snapshot();
        self.deps
            .sink
            .emit(AgentUpdate::Usage {
                context_used: snap.used,
                context_max: snap.max,
                compact: snap.compact,
                by_kind: snap.by_kind,
                report: reported,
            })
            .await;
    }

    /// 本 agent 是否还有在跑的后台命令。
    /// 这就是子 agent 的「等待」状态：允许它结束本轮、回 Idle，
    /// 任务完成通知（steer）会在下一步边界唤醒它继续
    async fn has_running_background_tasks(&self) -> bool {
        let Some(agent_id) = self.agent_id.as_deref() else {
            return false;
        };
        self.deps.execution.background.has_running(agent_id).await
    }

    /// 流式调用 LLM，收集文本回复和工具调用。
    ///
    /// 通过 retry 包装 Provider 调用，失败时自动指数退避重试。
    /// 聚合归句柄（GenerationStream），循环只把文本与思考增量播给 sink。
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
        let ProviderInput { system, messages } = self.deps.projector.project(&input.context);
        let tool_defs = input
            .context
            .tool_set()
            .map(|set| set.defs())
            .unwrap_or(&[]);
        // 建立 + 读流：
        // - 建立失败：可重试错误按策略重试；超长错误上抛给 run 层兜底恢复
        // - 流中断且尚无产出：整请求重试（对用户无感）
        // - 流中断但已有产出：不重放，以 StreamInterrupted 上抛——
        //   run 层保全已产出文本、以可恢复错误收尾
        let mut attempt = 0u32;
        loop {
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

            let mut stream_error: Option<ProviderError> = None;
            let mut stream_ended = false;

            loop {
                tokio::select! {
                    // 用户 Ctrl+C：立即中断流式（不等流结束）。
                    // 否则 agent 在 await LLM 流期间不响应取消，要等整段生成完才停，看起来像"没真正中断"
                    _ = self.cancel.cancelled() => {
                        break;
                    }
                    event_result = stream.next() => {
                        let Some(event_result) = event_result else {
                            stream_ended = true;
                            break;
                        };
                        match event_result {
                            Ok(GenerationEvent::TextDelta { text }) => {
                                if !text.is_empty() {
                                    self.deps
                                        .sink
                                        .emit(AgentUpdate::TextDelta { text })
                                        .await;
                                }
                            }
                            Ok(GenerationEvent::ThinkingDelta { text }) => {
                                self.deps
                                    .sink
                                    .emit(AgentUpdate::ThinkingDelta { text })
                                    .await;
                            }
                            Ok(_) => {}
                            // 流中断不再直接失败：记下错误，循环外按「有无产出」
                            // 决定整请求重试（无产出）或保全收尾（有产出）
                            Err(e) => {
                                stream_error = Some(e);
                                break;
                            }
                        }
                    }
                }
            }

            // 正常读完：finish 把该收的收齐（流已到头，不再 poll）；
            // 取消 / 出错：就地取「到此刻为止」的部分，不再读流
            let reply = if stream_ended {
                stream
                    .finish()
                    .await
                    .map_err(|e| AgentError::ProviderError(e.to_string()))?
            } else {
                stream.into_reply()
            };

            let Some(e) = stream_error else {
                return Ok(ModelOutput {
                    text_response: reply.text,
                    thinking: reply.thinking,
                    thinking_signature: reply.thinking_signature,
                    tool_calls: reply
                        .tool_calls
                        .into_iter()
                        .map(|call| PendingToolCall {
                            id: call.id,
                            name: call.name,
                            args_json: call.arguments,
                            name_note: None,
                        })
                        .collect(),
                    usage: reply.usage,
                });
            };
            // 流中断：已有产出不重放（内容会重复、界面撕裂）——保全后由 run
            // 层落盘收尾；尚无产出按可重试处理，整请求重来（对用户无感）
            if !reply.text.is_empty() || !reply.thinking.is_empty() {
                return Err(AgentError::StreamInterrupted {
                    text: reply.text,
                    thinking: reply.thinking,
                });
            }
            if attempt >= self.retry_policy.max_retries {
                return Err(AgentError::StreamError(e.to_string()));
            }
            attempt += 1;
            tracing::warn!(attempt, error = ?e, "流中断且尚无产出，整请求重试");
            tokio::time::sleep(self.retry_policy.backoff(attempt)).await;
        }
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

        let msg = LedgerMessage::assistant_blocks(
            MessageSender::new(MessageSender::ASSISTANT),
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
                    text: self.deps.prompt.cancelled_tool_result(),
                }],
                is_error: true,
                artifact: None,
            })
            .collect();
        let msg = LedgerMessage::tool_results(MessageSender::new(MessageSender::TOOL), content);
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
            let msg = LedgerMessage::tool_results(MessageSender::new(MessageSender::TOOL), content);
            self.persist_message(msg).await?;
        }
        // 每个结果发事件：summary 是工具给的界面摘要（客户端只管画），
        // result_summary 是截断的内容（见 tool_call_end_summary）。结果先落盘、
        // 事件后发：补发时从账本重建这一条，取到的就是这次的结果
        for o in results {
            self.deps
                .sink
                .emit(AgentUpdate::ToolCallEnd {
                    id: o.id,
                    result_summary: tool_call_end_summary(
                        &o.result.content,
                        o.result.is_error(),
                        o.result.artifact.as_ref(),
                    ),
                    summary: o.summary,
                    is_error: o.result.is_error(),
                })
                .await;
        }
        Ok(())
    }

    /// 落定公共段（完成/取消/失败共用）：RunEnded 落库 → 一次锁内销账 +
    /// 置终态 → 广播收口信号 → stats 计数。差异由三个包装表达，这里只有一份流程
    ///
    /// 收口信号不在这里挑：一轮的终态在 RunEnded 里已经写下，事件从同一个
    /// 字段派生，所以成功、取消、失败发出去的必然是同一个 RunSettled，只有
    /// outcome 不同。
    /// 让每条路径各自带一个事件进来，等于把「什么算收口」的判断散回调用点。
    /// 失败路径就曾因此只发 Error 不发收口信号，客户端只能等事件流关闭才知道这一轮结束了
    async fn settle_run(
        &self,
        run: RunEnded,
        state: AgentRunState,
        record: fn(&crate::agent::tool_stats::AgentStats),
    ) {
        let outcome = run.outcome;
        if let Err(error) = self.persist(HistoryWrite::RunEnded { run }) {
            tracing::warn!(%error, "RunEnded 写入失败");
        }
        {
            // 一次锁内双操作，不留中间态窗口
            let mut rt = self.runtime.lock().await;
            rt.finish_request();
            rt.set_state(state);
        }
        self.deps
            .sink
            .emit(AgentUpdate::RunSettled { outcome })
            .await;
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
                at: crate::agent::time::now_iso(),
            },
            AgentRunState::Settled,
            match outcome {
                RunOutcome::Cancelled => crate::agent::tool_stats::AgentStats::record_cancelled,
                _ => crate::agent::tool_stats::AgentStats::record_completed,
            },
        )
        .await;
    }

    /// 投递排队的输入（待投递队列的消费点）：每条走正常 user 消息路径
    ///（写日志 + 进消息窗口），逐条销账（InputClaimed）并广播。
    /// 逐条而不是批量：批量销账在中途崩溃时整批都算「未销」，重启重投，
    /// 已写日志的那条会重复出现一次。广播与手动取回（上层的 dequeue_input）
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
            self.deps
                .sink
                .emit(AgentUpdate::InputClaimed { id, source })
                .await;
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
                .resolve_route(
                    &fb_model,
                    turn_model.agent_config.temperature,
                    turn_model.agent_config.thinking.as_deref(),
                )
                .ok()?
        };
        Some(StepInput {
            model,
            provider: Some(provider),
            context: input.context.clone(),
        })
    }

    /// 失败落定：先广播 Error（出了什么事），再走公共落定段（这一轮结束了）；
    /// 错误原样返回（调用点统一写 return Err(self.settle_failed(e).await)，
    /// 错误文案直达调用方）
    ///
    /// 两个事件职责不重叠：Error 是内容，RunSettled 是收口信号。失败因此和
    /// 成功、取消一样只有一个收口出口，客户端不必再判断「Error 算不算结束」
    async fn settle_failed(&self, err: AgentError) -> AgentError {
        let message = err.to_string();
        self.deps
            .sink
            .emit(AgentUpdate::Error {
                message: message.clone(),
            })
            .await;
        self.settle_run(
            RunEnded {
                outcome: RunOutcome::Failed,
                error: Some(message),
                at: crate::agent::time::now_iso(),
            },
            AgentRunState::Error,
            crate::agent::tool_stats::AgentStats::record_error,
        )
        .await;
        err
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::context::{ContextLimits, ContextPolicy, ContextProjector};
    use crate::agent::hook::HookEngine;
    use crate::agent::inbox::{DeliveryTiming, InboundSource};
    use crate::agent::ledger::LedgerMessage;
    use crate::agent::permission::PermissionEngine;
    use crate::agent::runtime::tool_gate::ToolGate;
    use crate::agent::runtime::{AgentConfig, AgentRuntime, ExecutionResources};
    use crate::agent::tool_stats::AgentStats;
    use crate::agent::tools::{
        EventSink, HistoryQuery, HistoryQuerySource, HistorySearchHit, ToolRegistry, ToolResult,
    };
    use crate::model::{ModelInfo, ModelRegistry, ProviderInfo};
    use crate::provider::{GenerationEventStream, Provider, ProviderConfig, ProviderError};
    use crate::tests::{NoCompaction, ScriptedProvider, call_stream, reply_stream};

    #[test]
    fn tool_result_event_includes_artifact_reference() {
        let mut result = ToolResult::ok("preview");
        result.artifact = Some(crate::vocabulary::ToolArtifactRef {
            path: "/tmp/tool-result.txt".into(),
            original_bytes: 42_000,
        });

        let summary =
            tool_call_end_summary(&result.content, result.is_error(), result.artifact.as_ref());

        assert!(summary.contains("preview"));
        assert!(summary.contains("/tmp/tool-result.txt"));
        assert!(summary.contains("42000 bytes"));
    }

    // ─── 事件出口：循环发出的每一条都经 sink ──────────────────

    /// 记录型事件出口：循环发出的每一条按序留下，用例断言种类与顺序
    #[derive(Default)]
    struct RecordingSink {
        updates: std::sync::Mutex<Vec<AgentUpdate>>,
    }

    #[async_trait::async_trait]
    impl EventSink for RecordingSink {
        async fn emit(&self, update: AgentUpdate) {
            self.updates
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(update);
        }
    }

    impl RecordingSink {
        fn take_updates(&self) -> Vec<AgentUpdate> {
            std::mem::take(&mut *self.updates.lock().unwrap_or_else(|e| e.into_inner()))
        }
    }

    /// 事件种类（带关键载荷）：断言顺序时一眼看得出是哪一条
    fn kind(update: &AgentUpdate) -> String {
        match update {
            AgentUpdate::TextDelta { .. } => "TextDelta".to_string(),
            AgentUpdate::ThinkingDelta { .. } => "ThinkingDelta".to_string(),
            AgentUpdate::InputQueued { .. } => "InputQueued".to_string(),
            AgentUpdate::InputClaimed { .. } => "InputClaimed".to_string(),
            AgentUpdate::ToolCallBegin { .. } => "ToolCallBegin".to_string(),
            AgentUpdate::ToolProgress { .. } => "ToolProgress".to_string(),
            AgentUpdate::ToolCallEnd { .. } => "ToolCallEnd".to_string(),
            AgentUpdate::PermissionRequired { .. } => "PermissionRequired".to_string(),
            AgentUpdate::StepProgress { step } => format!("StepProgress({step})"),
            AgentUpdate::PhaseChanged { phase } => format!("PhaseChanged({phase:?})"),
            AgentUpdate::Usage { .. } => "Usage".to_string(),
            AgentUpdate::SystemNotice { .. } => "SystemNotice".to_string(),
            AgentUpdate::UserQuestionRequired { .. } => "UserQuestionRequired".to_string(),
            AgentUpdate::LoopEnd => "LoopEnd".to_string(),
            AgentUpdate::RunSettled { outcome } => format!("RunSettled({outcome:?})"),
            AgentUpdate::Error { .. } => "Error".to_string(),
        }
    }

    struct NoHistory;

    impl HistoryQuerySource for NoHistory {
        fn search(&self, _query: HistoryQuery) -> Result<Vec<HistorySearchHit>, String> {
            Ok(Vec::new())
        }
    }

    /// 能真跑一轮的 loop 夹具：脚本化假模型 + 真实工具箱 + 记录型出口
    struct LoopRig {
        scope_id: String,
        runtime: Arc<Mutex<crate::agent::runtime::AgentRuntime>>,
        deps: RuntimeDeps,
        cancel: tokio_util::sync::CancellationToken,
        context_manager: Arc<Mutex<ContextManager>>,
        permission: Arc<Mutex<PermissionEngine>>,
        recorder: Arc<RecordingSink>,
    }

    impl LoopRig {
        fn loop_runner(&self) -> AgentLoop {
            // 执行门是轮级对象：每轮新建一份（取消令牌与编辑快照点一轮一份）
            let tool_runner: Arc<dyn ToolRunner> = Arc::new(ToolGate::new(
                self.deps.clone(),
                self.runtime.clone(),
                self.permission.clone(),
                self.context_manager.clone(),
                self.cancel.clone(),
                None,
            ));
            AgentLoop::new(
                self.scope_id.clone(),
                None,
                self.deps.clone(),
                self.cancel.clone(),
                self.context_manager.clone(),
                tool_runner,
                self.runtime.clone(),
            )
        }

        /// 取走至今记录的全部事件（断言之间清空，两轮互不掺和）
        fn recorded_kinds(&self) -> Vec<String> {
            self.recorder.take_updates().iter().map(kind).collect()
        }
    }

    /// 返回的工作目录必须绑到变量上活到用例结尾（见下 call site）
    async fn loop_rig(
        script: Vec<Result<GenerationEventStream, ProviderError>>,
    ) -> (LoopRig, tempfile::TempDir) {
        crate::tests::init_test_data_root();
        let dir = tempfile::tempdir().expect("系统临时目录不可用");
        let provider = Arc::new(ScriptedProvider::new(script));
        let mut info = ProviderInfo::blank("mock");
        info.models = vec![ModelInfo::Detailed {
            id: "mock-1".to_string(),
            vision: false,
            ctx: None,
        }];
        let registry = ModelRegistry::from_providers_with(
            vec![(ProviderConfig::default(), info)],
            "mock-1".to_string(),
            Arc::new(move |_: &ProviderConfig| provider.clone() as Arc<dyn Provider>),
        )
        .expect("装配测试用的模型登记表");
        let recorder = Arc::new(RecordingSink::default());
        let sink: Arc<dyn EventSink> = recorder.clone();
        let deps = RuntimeDeps {
            models: Arc::new(std::sync::RwLock::new(registry)),
            tools: Arc::new(ToolRegistry::new()),
            context_limits: Arc::new(std::sync::RwLock::new(ContextLimits::default())),
            execution: Arc::new(ExecutionResources::new_for_test()),
            hooks: Arc::new(std::sync::RwLock::new(HookEngine::new(vec![]))),
            artifact_store: Arc::new(crate::tests::TestArtifactStore),
            edit_snapshots: Arc::new(crate::tests::TestEditSnapshots),
            stats: Arc::new(AgentStats::new()),
            sink,
            projector: Arc::new(ContextProjector),
            transform: Arc::new(NoCompaction),
            surface: Arc::new(crate::tests::AllToolsSurface),
            prompt: Arc::new(crate::tests::TestPrompt::default()),
            probe: Arc::new(crate::tests::TestProbe),
            sensitive_files: Vec::new(),
            persist_fn: Arc::new(|_| Ok(())),
            input_persist_fn: Arc::new(|_| Ok(())),
            history: Arc::new(NoHistory),
        };
        let runtime = Arc::new(Mutex::new(AgentRuntime::new(
            AgentConfig {
                working_dir: dir.path().to_path_buf(),
                ..AgentConfig::default()
            },
            &ContextPolicy::default(),
            Vec::new(),
            tokio_util::sync::CancellationToken::new(),
            deps.clone(),
        )));
        {
            let mut rt = runtime.lock().await;
            rt.enqueue(
                DeliveryTiming::NextStep,
                "input-1".to_string(),
                LedgerMessage::user("你好"),
                InboundSource::User,
            );
        }
        let (cancel, context_manager, permission) = {
            let rt = runtime.lock().await;
            (
                rt.cancel.clone(),
                rt.context_manager.clone(),
                rt.permission.clone(),
            )
        };
        (
            LoopRig {
                scope_id: "sink-order".to_string(),
                runtime,
                deps,
                cancel,
                context_manager,
                permission,
                recorder,
            },
            dir,
        )
    }

    /// 循环发出的每一种事件都经 sink，且顺序与逐条广播一致：一轮里从 claim
    /// 到落定的全部信号按发生序到达；失败路径（Error → RunSettled）同样不漏
    #[tokio::test]
    async fn every_loop_event_reaches_the_sink_in_emission_order() {
        let (rig, _dir) = loop_rig(vec![
            // 半截 JSON：整批丢弃，请模型重发（SystemNotice）
            call_stream("current_time", "{\""),
            // 合法调用：工具真跑（ToolCallBegin / ToolCallEnd / LoopEnd）
            call_stream("current_time", "{}"),
            // 最终回答（ThinkingDelta / TextDelta）
            reply_stream("想一想", "完成了"),
            // 第二轮：建立即失败（StreamParse 不可重试，不拖退避）
            Err(ProviderError::StreamParse("mock 建立失败".to_string())),
        ])
        .await;

        rig.loop_runner().run().await.expect("第一轮正常收尾");
        assert_eq!(
            rig.recorded_kinds(),
            vec![
                "InputClaimed",
                "PhaseChanged(PreparingStep)",
                "Usage",
                "StepProgress(0)",
                "PhaseChanged(GeneratingModel)",
                "Usage",
                "SystemNotice",
                "Usage",
                "StepProgress(1)",
                "PhaseChanged(GeneratingModel)",
                "Usage",
                "PhaseChanged(ExecutingTools)",
                "ToolCallBegin",
                "ToolCallEnd",
                "LoopEnd",
                "PhaseChanged(PreparingStep)",
                "Usage",
                "StepProgress(2)",
                "PhaseChanged(GeneratingModel)",
                "ThinkingDelta",
                "TextDelta",
                "Usage",
                "PhaseChanged(Completed)",
                "RunSettled(Completed)",
            ]
        );

        let result = rig.loop_runner().run().await;
        assert!(result.is_err(), "模型建立失败：这一轮以错误收尾");
        assert_eq!(
            rig.recorded_kinds(),
            vec![
                "PhaseChanged(PreparingStep)",
                "Usage",
                "StepProgress(0)",
                "PhaseChanged(GeneratingModel)",
                "PhaseChanged(Failed)",
                "Error",
                "RunSettled(Failed)",
            ]
        );
    }
}
