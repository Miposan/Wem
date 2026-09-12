//! Agentic Loop — 编排核心
//!
//! 驱动 "LLM 思考 → 工具调用 → 结果反馈 → 再思考" 的循环。
//!
//! ## 整体架构
//!
//! AgentLoop 是 Wem Agent 的执行引擎。每次用户发消息，run() 被调用，
//! 进入一个不限步数的循环（靠模型不再调用工具结束）：
//!
//! ```text
//! run() 循环:
//!   ┌──────────────────────────────────────┐
//!   │ 1. prepare_turn()                    │
//!   │    - 构建 system prompt              │
//!   │    - 截断/压缩过长的历史消息          │
//!   │                                      │
//!   │ 2. stream_model_response()           │
//!   │    - 调用 LLM（流式）                │
//!   │    - 收集文本回复 + 工具调用          │
//!   │                                      │
//!   │ 3. execute_tools()                   │
//!   │    - 权限检查                        │
//!   │    - 并行执行 Auto 工具              │
//!   │    - 顺序等待 Ask 工具的用户审批      │
//!   │                                      │
//!   │ 4. 无工具调用 → 循环结束              │
//!   │    有工具调用 → 回到步骤 1            │
//!   └──────────────────────────────────────┘
//! ```
//!
//! ## 设计要点
//!
//! - 工具并行执行：同一轮中 LLM 可能返回多个 tool_call（比如同时读几个文件），
//!   它们之间没有数据依赖，用 join_all 并行执行。
//! - Provider 重试：LLM 调用失败时自动重试（指数退避），详见 retry 模块。
//! - 分层上下文管理：先截断过长的 tool result（零成本），再 LLM 摘要（兜底）。
//! - 权限四态决策：见 permission 模块。引擎按纵深防御返回 Allow/Deny/Ask，
//!   用户审批结果（AllowOnce/AllowAlways/Deny/DenyAlways）经 apply_approval 落规则。
//! - 取消支持：通过 CancellationToken 随时中断循环。
//! - 事件广播：循环的每个阶段变化、文本增量、工具调用结果都通过 broadcast channel 发出，
//!   供 SSE 推送、UI 更新等消费。

use std::collections::HashMap;
use std::sync::Arc;

use futures::StreamExt;
use tokio::sync::Mutex;

use crate::agent::context::{AssembleRequest, ContextManager};
use crate::agent::model_registry::ModelRegistry;
use crate::agent::permission::PermissionEngine;

use crate::agent::provider::{ContentBlock, Message, Role, StreamEvent, TokenUsage, ToolDef};
use crate::agent::retry::{self, RetryPolicy};
use wem_protocol::event::{AgentEvent, Phase, SessionState};

use crate::agent::session::events::{SessionEvent, TurnEndReason};
use crate::agent::session::{Session, MAIN_ACTOR, USER_ACTOR};
use crate::agent::tools::{ToolRegistry, ToolResult};

/// 同一批工具调用中，并发执行（只读批）的最大并行度
pub(crate) const MAX_TOOL_CONCURRENCY: usize = 8;

/// 连续失败保护阈值：连续 N 轮工具调用全部失败 → 终止循环（防模型死循环烧 token）
const MAX_CONSECUTIVE_TOOL_FAILURES: u32 = 4;

/// 把超大工具输出写到系统临时文件，返回路径（供结果引用，对标 Claude Code maxResultSizeChars 落盘）
pub(crate) fn write_tool_output(content: &str) -> std::io::Result<std::path::PathBuf> {
    let dir = std::env::temp_dir().join("wem-tools");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}.txt", uuid::Uuid::new_v4()));
    std::fs::write(&path, content)?;
    Ok(path)
}

/// 会话事件写入回调（SessionManager 注入：session_id + actor + 事件 → append-only 落库）。
/// 唯一写入路径：首条用户消息在回调内部触发会话物化。
pub type PersistFn = Arc<dyn Fn(&str, &str, SessionEvent) + Send + Sync>;

/// 一次消息的循环执行体：每条消息新建实例，跑完即弃（hub 的 start_chat_stream
/// spawn 后自生自灭）。跨轮延续的状态（计量、审批等待、事件流）不住在实例里，
/// 住在下面各字段指向的共享容器里——实例无状态，随手扔。
pub struct AgentLoop {
    /// 模型路由表（模型名 → 端点 provider；daemon 级，热重载原地换）
    registry: Arc<std::sync::RwLock<ModelRegistry>>,
    /// 工具注册表，按名称查找工具（daemon 级）
    pub(crate) tools: Arc<ToolRegistry>,
    /// 权限引擎（deny/ask 黑名单 + 危险路径保护；daemon 级）
    pub(crate) permission: Arc<Mutex<PermissionEngine>>,
    /// 上下文管理器（组装/压缩/计量；会话级，跨 turn 存活，窗口上限从 snapshot 拿）
    pub(crate) context_manager: Arc<Mutex<ContextManager>>,
    /// LLM 调用重试策略
    retry_policy: RetryPolicy,
    /// 事件广播发送端（流式推给客户端；经全局汇聚通道转发）
    pub(crate) event_tx: tokio::sync::broadcast::Sender<AgentEvent>,
    /// 取消令牌：轮级，start_chat_stream 每次发新的（一次性信号，不换会废掉会话）
    pub(crate) cancel: tokio_util::sync::CancellationToken,
    /// 会话事件写入回调（append-only；首条用户消息在回调内部触发会话物化）
    persist_fn: PersistFn,
    /// 生命周期 hooks（PreToolUse/PostToolUse；daemon 级，共享可替换，热重载生效）
    pub(crate) hooks: Arc<std::sync::RwLock<crate::agent::hooks::HookEngine>>,
    /// 全局统计聚合器（daemon 级，跨 session 累计）
    stats: Arc<crate::agent::stats::AgentStats>,
    /// 会话运行时状态（审批等待 / 请求去重；会话级）
    pub(crate) runtime: Arc<Mutex<crate::agent::session::AgentRuntime>>,
}

/// LLM 返回的待执行工具调用
pub(crate) struct PendingToolCall {
    pub(crate) id: String,           // tool_use_id，用于将工具结果与调用配对
    pub(crate) name: String,         // 工具名称
    pub(crate) args_json: String,    // 工具参数的 JSON 字符串（可能跨多个 delta 片段拼接）
}

/// 内核阶段状态机：转换必须遵循有向图，防止非法跳转。
/// 直接用协议层 Phase（不设独立内核枚举，避免重复类型 + 样板转换）。
fn can_transition(from: Phase, to: Phase) -> bool {
    use Phase::*;

    if from == to {
        return true;
    }

    matches!(
        (from, to),
        (Initializing, PreparingTurn)
            | (Initializing, Cancelled)
            | (Initializing, Failed)
            | (PreparingTurn, StreamingModel)
            | (PreparingTurn, Completed)
            | (PreparingTurn, Cancelled)
            | (PreparingTurn, Failed)
            | (StreamingModel, ExecutingTools)
            | (StreamingModel, Completed)
            | (StreamingModel, Cancelled)
            | (StreamingModel, Failed)
            | (ExecutingTools, PreparingTurn)
            | (ExecutingTools, Cancelled)
            | (ExecutingTools, Failed)
    )
}

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("Invalid loop phase transition: {0}")]
    InvalidPhaseTransition(String),

    #[error("Provider request failed: {0}")]
    ProviderError(String),

    #[error("Stream processing failed: {0}")]
    StreamError(String),
}

/// 每一轮 LLM 调用的输入参数
struct TurnInput {
    model: String,                          // 本次使用的模型（空名已在 prepare 回退默认）
    /// 路由结果（turn 开始时解析一次；None = 未注册，stream 阶段报错）。
    /// 不二次解析的原因：热重载落在 turn 中途时，同一 turn 的组装计量与
    /// 实际请求会错位到不同 provider
    provider: Option<Arc<dyn crate::agent::provider::Provider>>,
    system: String,                         // system prompt
    tool_defs: Vec<ToolDef>,                // 工具定义（发给 LLM 的格式）
    allowed_tools: Vec<String>,             // 允许使用的工具名列表
    working_dir: std::path::PathBuf,        // 工作目录（传给工具）
    messages: Vec<Message>,                 // 对话历史（可能已被截断/压缩）
    temperature: f32,                       // 采样温度
    /// 会话级请求选项覆盖（思考档位；None = 端点默认）。TurnInput 构造共用。
    overrides: Option<wem_protocol::provider::RequestOptions>,
}

/// 会话配置 → 请求选项覆盖。字符串档位到协议字段的映射见
/// RequestOptions::from_thinking（唯一映射点，本函数只做 None 透传）。
fn session_overrides(
    config: &wem_protocol::session::AgentConfig,
) -> Option<wem_protocol::provider::RequestOptions> {
    config
        .thinking
        .as_deref()
        .map(wem_protocol::provider::RequestOptions::from_thinking)
}

/// LLM 单轮响应的解析结果
struct ModelOutput {
    text_response: String,                  // LLM 的文本回复
    thinking: String,                       // 思考链全文（工具轮必须回传，见 message.rs 头注释）
    tool_calls: Vec<PendingToolCall>,       // LLM 请求的工具调用列表
    usage: Option<TokenUsage>,              // 本次调用的 token 用量（供状态栏显示）
}

impl AgentLoop {
    /// 十个依赖直传（曾包成 AgentLoopDeps 一层——单组装点时纯搬运，
    /// fork 落地出现第二组装点、需要半包派生时再引入）
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        registry: Arc<std::sync::RwLock<ModelRegistry>>,
        tools: Arc<ToolRegistry>,
        event_tx: tokio::sync::broadcast::Sender<AgentEvent>,
        cancel: tokio_util::sync::CancellationToken,
        persist_fn: PersistFn,
        context_manager: Arc<Mutex<ContextManager>>,
        permission: Arc<Mutex<PermissionEngine>>,
        hooks: Arc<std::sync::RwLock<crate::agent::hooks::HookEngine>>,
        stats: Arc<crate::agent::stats::AgentStats>,
        runtime: Arc<Mutex<crate::agent::session::AgentRuntime>>,
    ) -> Self {
        Self {
            registry,
            tools,
            permission,
            context_manager,
            retry_policy: RetryPolicy::default(),
            event_tx,
            cancel,
            persist_fn,
            hooks,
            stats,
            runtime,
        }
    }

    fn advance_phase(&self, current: &mut Phase, next: Phase) -> Result<(), AgentError> {
        if can_transition(*current, next) {
            let _ = self.event_tx.send(AgentEvent::PhaseChanged { phase: next });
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
    /// 准备轮次 → 调用 LLM → 执行工具 → 如果有工具调用则继续循环，否则完成。
    pub async fn run(&self, session: &Arc<Mutex<Session>>, user_msg: String) -> Result<(), AgentError> {
        let mut phase = Phase::Initializing;

        let session_id = {
            let mut r = session.lock().await;
            let msg = Message::user(user_msg);
            // 事件追加（首条用户消息在回调内部触发会话物化）+ 内存派生缓存
            (self.persist_fn)(&r.id, USER_ACTOR, SessionEvent::Message { message: msg.clone() });
            r.push_message(msg);
            self.runtime.lock().await.set_state(SessionState::Running);
            r.id.clone()
        };
        (self.persist_fn)(&session_id, MAIN_ACTOR, SessionEvent::TurnStart);

        self.advance_phase(&mut phase, Phase::PreparingTurn)?;

        // 不限执行步数：靠"模型不再调用工具"结束（编码 agent 不设硬上限）。
        // 但加连续失败保护：模型持续产生失败工具调用（调错工具/坏参数/路径不存在）
        // 会无限重试烧 token——连续 N 轮全失败即终止（对标 Codex guardian/rollout 兜底）。
        let mut step = 0u32;
        let mut consecutive_failures = 0u32;
        loop {
            if self.cancel.is_cancelled() {
                (self.persist_fn)(&session_id, MAIN_ACTOR, SessionEvent::TurnEnd { reason: TurnEndReason::Aborted });
                self.advance_phase(&mut phase, Phase::Cancelled)?;
                self.finish_completed().await;
                self.stats.record_cancelled();
                return Ok(());
            }

            let turn = self.prepare_turn(session).await;

            // max_steps = 0 表示不限（UI 只显示当前 step）
            let _ = self.event_tx.send(AgentEvent::StepProgress { step, max_steps: 0 });
            step += 1;
            self.stats.record_turn();

            self.advance_phase(&mut phase, Phase::StreamingModel)?;
            let output = match self.stream_model_response(&turn).await {
                Ok(output) => output,
                Err(e) => {
                    (self.persist_fn)(&session_id, MAIN_ACTOR, SessionEvent::TurnEnd { reason: TurnEndReason::Failed });
                    self.advance_phase(&mut phase, Phase::Failed)?;
                    return Err(self.fail_session(e).await);
                }
            };

            self.persist_assistant_message(session, &output).await;

            // 流式被 Ctrl+C 中断（select 分支提前 break）：不再执行工具，直接收尾。
            // 但 assistant 可能已带 tool_use 落盘——补落「已取消」的 tool_result，
            // 守住 tool_use↔tool_result 配对（否则下次组装出现孤儿 tool_use，Anthropic 端点 400）
            if self.cancel.is_cancelled() {
                if !output.tool_calls.is_empty() {
                    self.persist_cancelled_tool_results(session, &session_id, &output.tool_calls).await;
                }
                (self.persist_fn)(&session_id, MAIN_ACTOR, SessionEvent::TurnEnd { reason: TurnEndReason::Aborted });
                self.advance_phase(&mut phase, Phase::Cancelled)?;
                self.finish_completed().await;
                self.stats.record_cancelled();
                return Ok(());
            }

            // 广播 token 用量：先校准（provider 真实 usage 对账），快照为单一真数。
            // usage 缺失（provider 不返回 / 流中断）也广播——context_used/context_max
            // 来自估算快照（assemble 已 reestimate），TUI 的 ctx% 不依赖 provider
            // 返回 usage（否则新会话永远看不到上下文占用）
            let (in_tok, out_tok) = if let Some(u) = &output.usage {
                self.context_manager.lock().await.calibrate(u.input_tokens, u.output_tokens);
                self.stats.record_tokens(u.input_tokens as u64, u.output_tokens as u64);
                (u.input_tokens, u.output_tokens)
            } else {
                (0, 0)
            };
            let snap = self.context_manager.lock().await.snapshot();
            let _ = self.event_tx.send(AgentEvent::Usage {
                input_tokens: in_tok,
                output_tokens: out_tok,
                context_used: snap.used,
                context_max: snap.max,
            });

            if output.tool_calls.is_empty() {
                (self.persist_fn)(&session_id, MAIN_ACTOR, SessionEvent::TurnEnd { reason: TurnEndReason::Completed });
                self.advance_phase(&mut phase, Phase::Completed)?;
                self.finish_completed().await;
                self.stats.record_completed();
                return Ok(());
            }

            self.advance_phase(&mut phase, Phase::ExecutingTools)?;
            // 截断防御：args 解析失败的调用不执行，直接产出错误 tool_result
            // （输出被 token 上限截断时参数是半截 JSON，执行结果不可预期；
            // 判错结果回传模型让它重发，且配对不变量不破——每个 tool_use
            // 都有对应 tool_result）
            let mut results: Vec<(String, ToolResult)> = Vec::new();
            let mut runnable: Vec<&PendingToolCall> = Vec::new();
            for tc in &output.tool_calls {
                if serde_json::from_str::<serde_json::Value>(&tc.args_json).is_ok() {
                    runnable.push(tc);
                } else {
                    tracing::warn!(tool = %tc.name, "tool_call 参数不是合法 JSON（疑似截断），跳过执行");
                    results.push((
                        tc.id.clone(),
                        ToolResult {
                            content: "参数无效（疑似输出被截断），请重新发起该调用".to_string(),
                            images: Vec::new(),
                            is_error: true,
                        },
                    ));
                }
            }
            let executed = self
                .execute_tools(
                    session,
                    &runnable,
                    &turn.allowed_tools,
                    &turn.working_dir,
                    &session_id,
                )
                .await;
            results.extend(executed);
            // Anthropic 协议要求 tool_result 与 tool_use 同序：execute_tools 并发执行
            // 返回完成序，需按调用序（output.tool_calls）回正，否则 anthropic/deepseek 端点 400。
            let results = Self::reorder_tool_results(results, &output.tool_calls);

            // 统计：把结果按 id 配对回工具名，记录每个工具的调用/失败次数
            let tool_stats: Vec<(&str, bool)> = results
                .iter()
                .map(|(id, r)| {
                    let name = output
                        .tool_calls
                        .iter()
                        .find(|tc| tc.id == *id)
                        .map(|tc| tc.name.as_str())
                        .unwrap_or("unknown");
                    (name, r.is_error)
                })
                .collect();
            self.stats.record_tools(&tool_stats);

            // 连续失败保护：本轮所有工具调用都失败 = 模型可能陷入错误循环（调错工具名/
            // 参数/路径）。有任一成功则重置；连续 MAX 轮全失败 → 终止，防无限烧 token。
            // 权限拒绝不计入失败：用户拒绝审批（或审批超时）是正常的把关，不是模型出错——
            // 连续拒绝（即使 4 次）不应误杀 agent。
            let all_failed = !results.is_empty()
                && results.iter().all(|(_, r)| r.is_error && !Self::is_permission_denied(r));
            if all_failed {
                consecutive_failures += 1;
            } else {
                consecutive_failures = 0;
            }
            if consecutive_failures >= MAX_CONSECUTIVE_TOOL_FAILURES {
                // 先把失败结果落库（模型能"看到"为什么失败），再终止
                self.persist_tool_results(session, &session_id, results).await;
                (self.persist_fn)(&session_id, MAIN_ACTOR, SessionEvent::TurnEnd { reason: TurnEndReason::Failed });
                self.advance_phase(&mut phase, Phase::Failed)?;
                return Err(self.fail_session(
                    AgentError::ProviderError(format!(
                        "已停止：连续 {} 轮工具调用全部失败（模型可能陷入错误循环）",
                        MAX_CONSECUTIVE_TOOL_FAILURES
                    )),
                )
                .await);
            }

            self.persist_tool_results(session, &session_id, results).await;
            // turn 边界信号（hook/扩展消费；UI 忽略）
            let _ = self.event_tx.send(AgentEvent::TurnEnd);
            self.advance_phase(&mut phase, Phase::PreparingTurn)?;
        }
    }

    /// 准备一轮 LLM 调用的输入——全部委托 ContextManager 组装（预算预判 +
    /// 分层组装 + 计量），loop 只做路由解析和产物转译。
    async fn prepare_turn(&self, session: &Arc<Mutex<Session>>) -> TurnInput {
        // 模型路由（空模型回退默认）
        let (agent_config, user_context) = {
            let rt = self.runtime.lock().await;
            (rt.config.clone(), rt.user_context.clone())
        };
        // 块作用域持锁取路由（guard 不跨 await；热重载后下一轮 read 到新 registry）
        let (model, provider, model_ctx) = {
            let registry = self.registry.read().expect("registry lock poisoned");
            let model = if agent_config.model.is_empty() {
                registry.default_model().to_string()
            } else {
                agent_config.model.clone()
            };
            let provider = registry.resolve(&model).map(|e| e.provider.clone());
            let model_ctx = registry.context_window(&model);
            (model, provider, model_ctx)
        };
        // 窗口按当前模型重设：解析规则（模型声明 > 全局默认）在 ContextManager
        self.context_manager.lock().await.set_window_for_model(model_ctx);

        let assembled = if let Some(route_provider) = provider.as_ref() {
            self.context_manager.lock().await.assemble(AssembleRequest {
                session: session.clone(),
                user_msg: Message::user(String::new()), // 触发消息已在会话流/缓存中
                actor: MAIN_ACTOR,
                user_context,
                agent_config: agent_config.clone(),
                tools: self.tools.clone(),
                provider: route_provider.clone(),
                model: model.clone(),
                persist: self.persist_fn.clone(),
            }).await
        } else {
            // 模型未注册：带空上下文走，stream_model_response 会报错
            return TurnInput {
                model,
                provider: None,
                system: crate::agent::context::system_fallback(
                    &agent_config.allowed_tools,
                    &self.tools,
                    &agent_config.working_dir,
                    agent_config.system_prompt_override.as_deref(),
                    agent_config.is_global,
                ),
                tool_defs: self.tools.tool_defs(&agent_config.allowed_tools),
                allowed_tools: agent_config.allowed_tools.clone(),
                working_dir: agent_config.working_dir.clone(),
                messages: session.lock().await.messages.clone(),
                temperature: agent_config.temperature,
                overrides: session_overrides(&agent_config),
            };
        };

        TurnInput {
            model,
            provider,
            system: assembled.system,
            tool_defs: assembled.tool_defs,
            allowed_tools: agent_config.allowed_tools.clone(),
            working_dir: agent_config.working_dir.clone(),
            messages: assembled.messages,
            temperature: agent_config.temperature,
            overrides: session_overrides(&agent_config),
        }
    }

    /// 流式调用 LLM，收集文本回复和工具调用。
    ///
    /// 通过 retry 包装 Provider 调用，失败时自动指数退避重试。
    /// 流式事件被解析为文本增量和工具调用片段，拼接为完整输出。
    async fn stream_model_response(&self, turn: &TurnInput) -> Result<ModelOutput, AgentError> {
        // 路由结果由 prepare_turn 解析一次后随 TurnInput 携带（turn 内一致性；
        // None = 模型未注册，此处报错）
        let model_name = turn.model.clone();
        let provider = turn.provider.clone().ok_or_else(|| {
            AgentError::ProviderError(format!(
                "模型 '{}' 未注册（无对应 provider 端点）",
                model_name
            ))
        })?;
        let system = turn.system.clone();
        let messages = turn.messages.clone();
        let tool_defs = turn.tool_defs.clone();
        let temperature = turn.temperature;
        let model = model_name;
        let overrides = turn.overrides.clone();

        let mut stream = retry::retry(&self.retry_policy, || {
            let p = provider.clone();
            let msgs = messages.clone();
            let tools = tool_defs.clone();
            let sys = system.clone();
            let m = model.clone();
            let o = overrides.clone();
            Box::pin(async move {
                p.stream(&sys, &msgs, &tools, temperature, Some(m.as_str()), o.as_ref()).await
            })
        })
        .await
        .map_err(|e| AgentError::ProviderError(e.to_string()))?;

        let mut text_response = String::new();
        let mut thinking_response = String::new();
        let mut tool_calls: Vec<PendingToolCall> = Vec::new();
        // 工具调用分槽累积：一轮可能并发多个调用（deepseek Responses 恒并行，
        // 官方文档明说 parallel_tool_calls 参数被忽略），Begin 开槽、Delta 按 id 找槽
        // 拼参、End 收槽——单槽会在并行流下把前一个调用的参数静默丢弃
        let mut pending_calls: Vec<PendingToolCall> = Vec::new();
        let mut usage: Option<TokenUsage> = None;

        loop {
            tokio::select! {
                // 用户 Ctrl+C：立即中断流式（不等流结束）—— 否则 agent 在 await LLM 流期间
                // 不响应取消，要等整段生成完才停，看起来像"没真正中断"
                _ = self.cancel.cancelled() => {
                    break;
                }
                event_result = stream.next() => {
                    let Some(event_result) = event_result else { break }; // 流结束
                    let event = event_result.map_err(|e| AgentError::StreamError(e.to_string()))?;
                    match event {
                        StreamEvent::TextDelta { text } => {
                            if !text.is_empty() {
                                text_response.push_str(&text);
                                let _ = self.event_tx.send(AgentEvent::TextDelta { text });
                            }
                        }
                        StreamEvent::ToolCallBegin { id, name } => {
                            pending_calls.push(PendingToolCall {
                                id,
                                name,
                                args_json: String::new(),
                            });
                        }
                        StreamEvent::ToolCallDelta { id, args_json } => {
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
                        StreamEvent::ToolCallEnd { id } => {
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
                        StreamEvent::Thinking { text } => {
                            // 扩展思考：累积全文（落历史，工具轮必须回传）+ 实时广播
                            // （chat 渲染淡色思考块，对标 Claude Code）
                            thinking_response.push_str(&text);
                            let _ = self.event_tx.send(AgentEvent::Thinking { text });
                        }
                        StreamEvent::Done { usage: u } => { usage = Some(u); break; }
                    }
                }
            }
        }

        // 收口：残槽（End 事件缺失——流被取消或异常中断时）也计入本轮，避免静默丢失
        tool_calls.append(&mut pending_calls);

        Ok(ModelOutput {
            text_response,
            thinking: thinking_response,
            tool_calls,
            usage,
        })
    }

    /// 将 LLM 的回复（文本 + 工具调用）写入会话历史（事件追加 + 内存缓存）。
    async fn persist_assistant_message(&self, session: &Arc<Mutex<Session>>, output: &ModelOutput) {
        if output.text_response.is_empty() && output.thinking.is_empty() && output.tool_calls.is_empty() {
            return;
        }

        let mut content_blocks = Vec::new();
        // 思考块放最前：模型输出顺序就是「思考 → 正文/工具调用」，
        // 回传时各协议按此顺序投影（Chat→reasoning_content 字段、Responses→reasoning item）
        if !output.thinking.is_empty() {
            content_blocks.push(ContentBlock::Thinking {
                text: output.thinking.clone(),
            });
        }
        if !output.text_response.is_empty() {
            content_blocks.push(ContentBlock::Text {
                text: output.text_response.clone(),
            });
        }

        for tc in &output.tool_calls {
            let args_val: serde_json::Value = serde_json::from_str(&tc.args_json)
                .unwrap_or(serde_json::Value::Null);
            content_blocks.push(ContentBlock::ToolUse {
                id: tc.id.clone(),
                name: tc.name.clone(),
                input: args_val,
            });
        }

        let msg = Message {
            role: crate::agent::provider::Role::Assistant,
            content: content_blocks,
        };
        let session_id = session.lock().await.id.clone();
        (self.persist_fn)(&session_id, MAIN_ACTOR, SessionEvent::Message { message: msg.clone() });
        session.lock().await.push_message(msg);
    }

    /// 将工具执行结果写入会话历史（事件追加 + 内存缓存），并发送结果摘要事件。
    ///
    /// Anthropic 协议：assistant 消息的多个 tool_use 后，必须紧跟一条user 消息含全部对应 tool_result（不能拆成多条）——deepseek-anthropic 端点严格执行。
    /// tool_result 是 agent 干活的产物，actor 记 main。
    /// 中断时补落 tool_result：assistant 的 tool_use 已落盘但工具未执行，不补则
    /// 下次组装出现孤儿 tool_use（Anthropic 端点 400）。补「已取消」的错误
    /// tool_result 与 tool_use 一一对应，守住 tool_use↔tool_result 配对不变量。
    async fn persist_cancelled_tool_results(
        &self,
        session: &Arc<Mutex<Session>>,
        session_id: &str,
        tool_calls: &[PendingToolCall],
    ) {
        let content: Vec<ContentBlock> = tool_calls
            .iter()
            .map(|tc| ContentBlock::ToolResult {
                tool_use_id: tc.id.clone(),
                content: vec![ContentBlock::Text { text: "已取消".to_string() }],
                is_error: true,
            })
            .collect();
        let msg = Message { role: Role::User, content };
        (self.persist_fn)(session_id, MAIN_ACTOR, SessionEvent::Message { message: msg.clone() });
        session.lock().await.push_message(msg);
    }

    async fn persist_tool_results(
        &self,
        session: &Arc<Mutex<Session>>,
        session_id: &str,
        results: Vec<(String, ToolResult)>,
    ) {
        // 同一轮的全部 tool_result 合并进一条 user 消息（与 assistant 的 tool_use 一一对应相邻）；
        // 工具层 ToolResult（文字 + 图片路径）在此组装成协议层块列表（Text + Image 子块）
        let content: Vec<ContentBlock> = results
            .iter()
            .map(|(tc_id, r)| {
                let mut blocks = vec![ContentBlock::Text { text: r.content.clone() }];
                blocks.extend(r.images.iter().map(|p| ContentBlock::Image { path: p.clone() }));
                ContentBlock::ToolResult {
                    tool_use_id: tc_id.clone(),
                    content: blocks,
                    is_error: r.is_error,
                }
            })
            .collect();
        {
            let msg = Message { role: Role::User, content };
            (self.persist_fn)(session_id, MAIN_ACTOR, SessionEvent::Message { message: msg.clone() });
            session.lock().await.push_message(msg);
        }
        // 每个结果发摘要事件（锁外，避免持锁 await）。上限 16KB：覆盖
        // apply_patch 的完整 diff（截断会让 UI 看不全改动），
        // 超大结果（整文件读取）仍截断——那是给模型看的，UI 只要摘要，
        // 恢复会话时 UI 侧另从持久化消息取全量
        for (tc_id, result) in results {
            let cap = result.content.floor_char_boundary(result.content.len().min(16_000));
            let summary = if result.is_error {
                format!("Error: {}", &result.content[..cap])
            } else {
                result.content[..cap].to_string()
            };
            let _ = self.event_tx.send(AgentEvent::ToolCallEnd {
                id: tc_id,
                result_summary: summary,
            });
        }
    }

    async fn finish_completed(&self) {
        self.runtime.lock().await.finish_request();
        self.runtime.lock().await.set_state(SessionState::Completed);
        let _ = self.event_tx.send(AgentEvent::RunSettled);
    }

    /// 按 tool_use 顺序重排工具执行结果（Anthropic 协议：tool_result 必须与 tool_use 同序）。
    /// execute_tools 并发执行（buffer_unordered）返回完成序，此处按调用序（tool_calls）回正。
    /// 个别缺失的结果（异常路径）追加在尾部，不丢弃。
    fn reorder_tool_results(
        mut results: Vec<(String, ToolResult)>,
        tool_calls: &[PendingToolCall],
    ) -> Vec<(String, ToolResult)> {
        let mut by_id: HashMap<String, (String, ToolResult)> = results
            .drain(..)
            .map(|r| (r.0.clone(), r))
            .collect();
        let mut ordered: Vec<(String, ToolResult)> = tool_calls
            .iter()
            .filter_map(|tc| by_id.remove(&tc.id))
            .collect();
        ordered.extend(by_id.into_values());
        ordered
    }

    /// 判断工具结果是否为"权限拒绝"（工具被 Deny / 审批被拒 / 审批超时）——
    /// 这类是用户把关或环境限制，不是模型出错，不应计入连续失败保护。
    fn is_permission_denied(r: &ToolResult) -> bool {
        r.content.starts_with("Permission denied")
    }

    async fn fail_session(&self, err: AgentError) -> AgentError {
        {
            self.runtime.lock().await.finish_request();
            self.runtime.lock().await.set_state(SessionState::Error);
        }
        let _ = self.event_tx.send(AgentEvent::Error {
            message: err.to_string(),
        });
        self.stats.record_error();
        err
    }
}
