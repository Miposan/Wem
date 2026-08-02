//! Agentic Loop — 编排核心
//!
//! 驱动 "LLM 思考 → 工具调用 → 结果反馈 → 再思考" 的循环。
//!
//! ## 整体架构
//!
//! AgentLoop 是 Wem Agent 的执行引擎。每次用户发消息，`run()` 被调用，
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
//! - **工具并行执行**：同一轮中 LLM 可能返回多个 tool_call（比如同时读几个文件），
//!   它们之间没有数据依赖，用 `join_all` 并行执行。
//! - **Provider 重试**：LLM 调用失败时自动重试（指数退避），详见 `retry` 模块。
//! - **分层上下文管理**：先截断过长的 tool result（零成本），再 LLM 摘要（兜底）。
//! - **权限四态决策**：见 `permission` 模块。引擎按纵深防御返回 Allow/Deny/Ask，
//!   用户审批结果（AllowOnce/AllowAlways/Deny/DenyAlways）经 `apply_approval` 落规则。
//! - **取消支持**：通过 CancellationToken 随时中断循环。
//! - **事件广播**：循环的每个阶段变化、文本增量、工具调用结果都通过 broadcast channel 发出，
//!   供 SSE 推送、UI 更新等消费。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use tokio::sync::Mutex;

use crate::agent::context::ContextManager;
use crate::agent::model_registry::ModelRegistry;
use crate::agent::permission::{ApprovalDecision, Decision, DecisionReason, PermissionEngine, ToolCall};
use crate::agent::prompt;
use crate::agent::provider::{ContentBlock, Message, Role, StreamEvent, TokenUsage, ToolDef};
use crate::agent::retry::{self, RetryPolicy};
use crate::agent::session::{AgentEvent, PendingApproval, Phase, Session, SessionState};
use crate::agent::tools::{ToolContext, ToolRegistry, ToolResult};

/// 同一批工具调用中，并发执行（只读批）的最大并行度
const MAX_TOOL_CONCURRENCY: usize = 8;

/// 连续失败保护阈值：连续 N 轮工具调用全部失败 → 终止循环（防模型死循环烧 token）
const MAX_CONSECUTIVE_TOOL_FAILURES: u32 = 4;

/// 把超大工具输出写到系统临时文件，返回路径（供结果引用，对标 Claude Code maxResultSizeChars 落盘）
fn write_tool_output(content: &str) -> std::io::Result<std::path::PathBuf> {
    let dir = std::env::temp_dir().join("wem-tools");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}.txt", uuid::Uuid::new_v4()));
    std::fs::write(&path, content)?;
    Ok(path)
}

pub struct AgentLoop {
    registry: Arc<ModelRegistry>,                    // 模型路由表（模型名 → 端点 provider）
    tools: Arc<ToolRegistry>,                         // 工具注册表，按名称查找工具
    permission: Arc<Mutex<PermissionEngine>>,           // 权限引擎（模式 + 规则 + 危险路径保护）
    context_manager: ContextManager,                  // 上下文窗口管理器（截断 + 压缩）
    max_context_tokens: u32,                          // 上下文窗口上限（状态栏 context% 显示用）
    retry_policy: RetryPolicy,                        // LLM 调用重试策略
    event_tx: tokio::sync::broadcast::Sender<AgentEvent>, // 事件广播发送端
    cancel: tokio_util::sync::CancellationToken,      // 取消令牌，用于中断循环
    persist_fn: Arc<dyn Fn(&str, &[Message]) + Send + Sync>, // 消息持久化回调
    hooks: crate::agent::hooks::HookEngine, // 生命周期 hooks（PreToolUse/PostToolUse/Stop）
    current_context_used: AtomicU32, // 当前会话上下文用量（token），每轮更新，get_context_remaining 用
}

/// LLM 返回的待执行工具调用
struct PendingToolCall {
    id: String,           // tool_use_id，用于将工具结果与调用配对
    name: String,         // 工具名称
    args_json: String,    // 工具参数的 JSON 字符串（可能跨多个 delta 片段拼接）
}

/// 循环阶段枚举，用于状态机和事件广播。
/// 阶段转换必须遵循 can_transition_to() 中定义的有向图，防止非法跳转。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopPhase {
    Initializing,       // 初始化，尚未进入循环
    PreparingTurn,      // 准备当前轮次（构建 prompt、压缩上下文）
    StreamingModel,     // 正在接收 LLM 流式响应
    ExecutingTools,     // 正在执行工具调用
    Completed,          // 正常完成（LLM 不再调用工具）
    Cancelled,          // 用户取消
    Failed,             // 出错
}

impl LoopPhase {
    fn can_transition_to(self, next: LoopPhase) -> bool {
        use LoopPhase::*;

        if self == next {
            return true;
        }

        matches!(
            (self, next),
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
}

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("Invalid loop phase transition: {0}")]
    InvalidPhaseTransition(String),

    #[error("Provider request failed after retries: {0}")]
    ProviderError(String),

    #[error("Stream processing failed: {0}")]
    StreamError(String),
}

/// 每一轮 LLM 调用的输入参数
struct TurnInput {
    model: String,                          // 本次使用的模型
    system: String,                         // system prompt
    tool_defs: Vec<ToolDef>,                // 工具定义（发给 LLM 的格式）
    allowed_tools: Vec<String>,             // 允许使用的工具名列表
    working_dir: std::path::PathBuf,        // 工作目录（传给工具）
    messages: Vec<Message>,                 // 对话历史（可能已被截断/压缩）
    temperature: f32,                       // 采样温度
}

/// LLM 单轮响应的解析结果
struct ModelOutput {
    text_response: String,                  // LLM 的文本回复
    tool_calls: Vec<PendingToolCall>,       // LLM 请求的工具调用列表
    usage: Option<TokenUsage>,              // 本次调用的 token 用量（供状态栏显示）
}

impl AgentLoop {
    pub fn new(
        registry: Arc<ModelRegistry>,
        tools: Arc<ToolRegistry>,
        event_tx: tokio::sync::broadcast::Sender<AgentEvent>,
        cancel: tokio_util::sync::CancellationToken,
        max_context_tokens: u32,
        persist_fn: Arc<dyn Fn(&str, &[Message]) + Send + Sync>,
        permission: Arc<Mutex<PermissionEngine>>,
        hooks: crate::agent::hooks::HookEngine,
    ) -> Self {
        Self {
            registry,
            tools,
            permission,
            context_manager: ContextManager::new(max_context_tokens),
            max_context_tokens,
            retry_policy: RetryPolicy::default(),
            event_tx,
            cancel,
            persist_fn,
            hooks,
            current_context_used: AtomicU32::new(0),
        }
    }

    fn advance_phase(
        &self,
        current: &mut LoopPhase,
        next: LoopPhase,
    ) -> Result<(), AgentError> {
        if current.can_transition_to(next) {
            let _ = self.event_tx.send(AgentEvent::PhaseChanged {
                phase: Phase::from_loop_phase(next),
            });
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
        let mut phase = LoopPhase::Initializing;

        let session_id = {
            let mut s = session.lock().await;
            s.push_message(Message::user(user_msg));
            s.set_state(SessionState::Running);
            s.id.clone()
        };
        self.persist(&session_id, session).await;

        self.advance_phase(&mut phase, LoopPhase::PreparingTurn)?;

        // 不限执行步数：靠"模型不再调用工具"结束（编码 agent 不设硬上限）。
        // 但加**连续失败保护**：模型持续产生失败工具调用（调错工具/坏参数/路径不存在）
        // 会无限重试烧 token——连续 N 轮全失败即终止（对标 Codex guardian/rollout 兜底）。
        let mut step = 0u32;
        let mut consecutive_failures = 0u32;
        loop {
            if self.cancel.is_cancelled() {
                self.advance_phase(&mut phase, LoopPhase::Cancelled)?;
                self.finish_completed(session).await;
                return Ok(());
            }

            let turn = self.prepare_turn(session).await;
            // 记录当前上下文用量（get_context_remaining 等工具据此自查剩余预算）
            self.current_context_used
                .store(ContextManager::estimate_tokens(&turn.messages), Ordering::Relaxed);

            // max_steps = 0 表示不限（UI 只显示当前 step）
            let _ = self.event_tx.send(AgentEvent::StepProgress { step, max_steps: 0 });
            step += 1;

            self.advance_phase(&mut phase, LoopPhase::StreamingModel)?;
            let output = match self.stream_model_response(&turn).await {
                Ok(output) => output,
                Err(e) => {
                    self.advance_phase(&mut phase, LoopPhase::Failed)?;
                    return Err(self.fail_session(session, e).await);
                }
            };

            self.persist_assistant_message(session, &output).await;

            // 流式被 Ctrl+C 中断（select 分支提前 break）：不再执行工具，直接收尾
            if self.cancel.is_cancelled() {
                self.advance_phase(&mut phase, LoopPhase::Cancelled)?;
                self.finish_completed(session).await;
                return Ok(());
            }

            // 广播 token 用量（状态栏 context% / 累计 tokens 显示）
            if let Some(u) = &output.usage {
                let _ = self.event_tx.send(AgentEvent::Usage {
                    input_tokens: u.input_tokens,
                    output_tokens: u.output_tokens,
                    context_used: u.input_tokens,
                    context_max: self.max_context_tokens,
                });
            }

            if output.tool_calls.is_empty() {
                self.persist(&session_id, session).await;
                self.advance_phase(&mut phase, LoopPhase::Completed)?;
                self.finish_completed(session).await;
                return Ok(());
            }

            self.advance_phase(&mut phase, LoopPhase::ExecutingTools)?;
            let results = self
                .execute_tools(
                    session,
                    &output.tool_calls,
                    &turn.allowed_tools,
                    &turn.working_dir,
                    &session_id,
                )
                .await;
            // Anthropic 协议要求 tool_result 与 tool_use **同序**：execute_tools 并发执行
            // 返回完成序，需按调用序（output.tool_calls）回正，否则 anthropic/deepseek 端点 400。
            let results = Self::reorder_tool_results(results, &output.tool_calls);

            // 连续失败保护：本轮所有工具调用都失败 = 模型可能陷入错误循环（调错工具名/
            // 参数/路径）。有任一成功则重置；连续 MAX 轮全失败 → 终止，防无限烧 token。
            // **权限拒绝不计入失败**：用户拒绝审批（或审批超时）是正常的把关，不是模型出错——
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
                self.persist_tool_results(session, results).await;
                self.persist(&session_id, session).await;
                self.advance_phase(&mut phase, LoopPhase::Failed)?;
                return Err(self.fail_session(
                    session,
                    AgentError::ProviderError(format!(
                        "已停止：连续 {} 轮工具调用全部失败（模型可能陷入错误循环）",
                        MAX_CONSECUTIVE_TOOL_FAILURES
                    )),
                )
                .await);
            }

            self.persist_tool_results(session, results).await;
            self.persist(&session_id, session).await;
            self.advance_phase(&mut phase, LoopPhase::PreparingTurn)?;
        }
    }

    /// 准备一轮 LLM 调用的输入。
    ///
    /// 1. 锁定 session，构建 system prompt（含 workspace 注入）
    /// 2. 第一层压缩：截断过长的 tool result（零成本）
    /// 3. 第二层压缩：如果截断后仍超限，用 LLM 生成摘要
    async fn prepare_turn(&self, session: &Arc<Mutex<Session>>) -> TurnInput {
        let (model, system, tool_defs, allowed_tools, working_dir, mut messages, temperature) = {
            let s = session.lock().await;
            let system = prompt::build_system_prompt(
                &s.config.allowed_tools,
                &self.tools,
                &s.config.working_dir,
                s.config.system_prompt_override.as_deref(),
                Some(&s.user_context),
            );
            let tool_defs = self.tools.tool_defs(&s.config.allowed_tools);
            let temperature = s.config.temperature;
            let messages = s.messages.clone();
            (
                s.config.model.clone(),
                system,
                tool_defs,
                s.config.allowed_tools.clone(),
                s.config.working_dir.clone(),
                messages,
                temperature,
            )
        };

        // 第一层：截断过长的 tool result（零成本；阈值随上下文窗口动态调整）
        self.context_manager.truncate_tool_results(&mut messages);

        // 第二层：LLM 摘要（如果截断后仍超限；按会话 model 路由到对应端点）
        let sys_tokens = ContextManager::estimate_tokens(&[Message::assistant(&system)]);
        if self.context_manager.needs_compression(&messages, sys_tokens) {
            if let Some(entry) = self.registry.resolve(&model) {
                let _ = self
                    .context_manager
                    .compress(
                        &mut messages,
                        &system,
                        entry.provider.as_ref(),
                        Some(model.as_str()),
                    )
                    .await;
            }
            {
                let mut s = session.lock().await;
                s.messages = messages;
            }
            messages = session.lock().await.messages.clone();
        }

        TurnInput {
            model,
            system,
            tool_defs,
            allowed_tools,
            working_dir,
            messages,
            temperature,
        }
    }

    /// 流式调用 LLM，收集文本回复和工具调用。
    ///
    /// 通过 retry 包装 Provider 调用，失败时自动指数退避重试。
    /// 流式事件被解析为文本增量和工具调用片段，拼接为完整输出。
    async fn stream_model_response(&self, turn: &TurnInput) -> Result<ModelOutput, AgentError> {
        // 按会话模型路由到对应端点（路由层）。空模型（会话未指定，daemon/WS 创建时省略）
        // 回退默认模型名 —— 恢复旧实现"未指定用配置默认"的语义，provider 收到非空名。
        let model_name = if turn.model.is_empty() {
            self.registry.default_model().to_string()
        } else {
            turn.model.clone()
        };
        let entry = self
            .registry
            .resolve(&model_name)
            .ok_or_else(|| AgentError::ProviderError(format!("模型 '{}' 未注册（无对应 provider 端点）", model_name)))?;
        let provider = entry.provider.clone();
        let system = turn.system.clone();
        let messages = turn.messages.clone();
        let tool_defs = turn.tool_defs.clone();
        let temperature = turn.temperature;
        let model = model_name;

        let mut stream = retry::retry(&self.retry_policy, || {
            let p = provider.clone();
            let msgs = messages.clone();
            let tools = tool_defs.clone();
            let sys = system.clone();
            let m = model.clone();
            Box::pin(async move {
                p.stream(&sys, &msgs, &tools, temperature, Some(m.as_str())).await
            })
        })
        .await
        .map_err(|e| AgentError::ProviderError(e.to_string()))?;

        let mut text_response = String::new();
        let mut tool_calls: Vec<PendingToolCall> = Vec::new();
        let mut current_tool_call: Option<PendingToolCall> = None;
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
                            current_tool_call = Some(PendingToolCall {
                                id,
                                name,
                                args_json: String::new(),
                            });
                        }
                        StreamEvent::ToolCallDelta { args_json, .. } => {
                            if let Some(tc) = &mut current_tool_call {
                                tc.args_json.push_str(&args_json);
                            }
                        }
                        StreamEvent::ToolCallEnd { .. } => {
                            if let Some(tc) = current_tool_call.take() {
                                tool_calls.push(tc);
                            }
                        }
                        StreamEvent::Thinking { text } => {
                            // 扩展思考 delta → 广播（chat 渲染淡色思考块，对标 Claude Code）
                            let _ = self.event_tx.send(AgentEvent::Thinking { text });
                        }
                        StreamEvent::Done { usage: u } => { usage = Some(u); break; }
                    }
                }
            }
        }

        Ok(ModelOutput {
            text_response,
            tool_calls,
            usage,
        })
    }

    /// 将 LLM 的回复（文本 + 工具调用）写入会话历史。
    async fn persist_assistant_message(&self, session: &Arc<Mutex<Session>>, output: &ModelOutput) {
        if output.text_response.is_empty() && output.tool_calls.is_empty() {
            return;
        }

        let mut content_blocks = Vec::new();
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

        let mut s = session.lock().await;
        s.push_message(Message {
            role: crate::agent::provider::Role::Assistant,
            content: content_blocks,
        });
    }

    /// 将工具执行结果写入会话历史，并发送结果摘要事件。
    ///
    /// **Anthropic 协议**：assistant 消息的多个 `tool_use` 后，必须紧跟**一条**
    /// user 消息含全部对应 `tool_result`（不能拆成多条）——deepseek-anthropic 端点严格执行。
    async fn persist_tool_results(
        &self,
        session: &Arc<Mutex<Session>>,
        results: Vec<(String, ToolResult)>,
    ) {
        // 同一轮的全部 tool_result 合并进一条 user 消息（与 assistant 的 tool_use 一一对应相邻）
        let content: Vec<ContentBlock> = results
            .iter()
            .map(|(tc_id, r)| ContentBlock::ToolResult {
                tool_use_id: tc_id.clone(),
                content: r.content.clone(),
                is_error: r.is_error,
            })
            .collect();
        {
            let mut s = session.lock().await;
            s.push_message(Message { role: Role::User, content });
        }
        // 每个结果发摘要事件（锁外，避免持锁 await）
        for (tc_id, result) in results {
            let cap = result.content.floor_char_boundary(result.content.len().min(200));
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

    async fn finish_completed(&self, session: &Arc<Mutex<Session>>) {
        let mut s = session.lock().await;
        s.finish_request();
        s.set_state(SessionState::Completed);
        let _ = self.event_tx.send(AgentEvent::Done);
    }

/// 按 tool_use 顺序重排工具执行结果（Anthropic 协议：tool_result 必须与 tool_use 同序）。
/// `execute_tools` 并发执行（buffer_unordered）返回完成序，此处按调用序（tool_calls）回正。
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

    /// 通过回调函数持久化当前会话的所有消息。
    async fn persist(&self, session_id: &str, session: &Arc<Mutex<Session>>) {
        let msgs = session.lock().await.messages.clone();
        (self.persist_fn)(session_id, &msgs);
    }

    async fn fail_session(&self, session: &Arc<Mutex<Session>>, err: AgentError) -> AgentError {
        {
            let mut s = session.lock().await;
            s.finish_request();
            s.set_state(SessionState::Error);
        }
        let _ = self.event_tx.send(AgentEvent::Error {
            message: err.to_string(),
        });
        err
    }

    /// 执行工具调用（含权限检查、并发分批、审批）。
    ///
    /// 执行分两个阶段：
    /// 1. **权限检查 + 校验**（顺序）：args 解析 → validate_input → 权限引擎，
    ///    分为 Auto / Ask / Denied / Blocked / Invalid
    /// 2. **执行**：
    ///    - Auto 按 is_concurrency_safe 分批 —— 连续只读并入并发批（上限
    ///      MAX_TOOL_CONCURRENCY），写类串行（避免并行竞争）
    ///    - Blocked / Denied / Invalid 即时返回错误（Invalid 错误回灌模型修正）
    ///    - Ask 顺序等待用户审批
    async fn execute_tools(
        &self,
        session: &Arc<Mutex<Session>>,
        tool_calls: &[PendingToolCall],
        allowed_tools: &[String],
        working_dir: &std::path::Path,
        session_id: &str,
    ) -> Vec<(String, ToolResult)> {
        let allowed_set: HashSet<&str> = allowed_tools.iter().map(String::as_str).collect();
        let restricted = !allowed_set.is_empty();

        // Phase 1: 权限检查 + 输入校验
        enum Scheduled<'a> {
            // Auto(tc, args, concurrency_safe)：可执行，cs 决定并入并发批还是串行
            Auto(&'a PendingToolCall, serde_json::Value, bool),
            Ask(&'a PendingToolCall, serde_json::Value, Decision),
            Denied(&'a PendingToolCall),
            Blocked(&'a PendingToolCall),
            Invalid(&'a PendingToolCall, String), // args 解析 / 校验失败，错误回灌模型
        }

        let mut scheduled = Vec::with_capacity(tool_calls.len());
        {
            let mut gate = self.permission.lock().await;
            for tc in tool_calls {
                // args 解析：失败直接回灌错误（修早期 unwrap_or(Null) 静默吞）
                let args_val: serde_json::Value = match serde_json::from_str(&tc.args_json) {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = self.event_tx.send(AgentEvent::ToolCallBegin {
                            id: tc.id.clone(),
                            name: tc.name.clone(),
                            args: serde_json::Value::Null,
                        });
                        scheduled.push(Scheduled::Invalid(
                            tc,
                            format!("Invalid JSON args for {}: {}", tc.name, e),
                        ));
                        continue;
                    }
                };

                let _ = self.event_tx.send(AgentEvent::ToolCallBegin {
                    id: tc.id.clone(),
                    name: tc.name.clone(),
                    args: args_val.clone(),
                });

                if restricted && !allowed_set.contains(tc.name.as_str()) {
                    scheduled.push(Scheduled::Blocked(tc));
                    continue;
                }

                let decision = match self.tools.get(&tc.name) {
                    Some(tool) => {
                        // validate_input（独立阶段，权限之前；失败回灌模型）
                        if let Err(msg) = tool.validate_input(&args_val) {
                            scheduled.push(Scheduled::Invalid(tc, msg));
                            continue;
                        }
                        let call = ToolCall {
                            name: &tc.name,
                            path: tool.path_target(&args_val),
                            command: tool.command_target(&args_val),
                            is_read_only: tool.is_read_only(&args_val),
                            tool_decision: tool.check_permissions(&args_val),
                        };
                        gate.check(&call)
                    }
                    None => Decision::Deny {
                        message: format!("Unknown tool: {}", tc.name),
                        reason: DecisionReason::Default,
                    },
                };
                match decision {
                    Decision::Allow { .. } => {
                        let cs = self
                            .tools
                            .get(&tc.name)
                            .map(|t| t.is_concurrency_safe(&args_val))
                            .unwrap_or(false);
                        scheduled.push(Scheduled::Auto(tc, args_val, cs));
                    }
                    Decision::Deny { .. } => scheduled.push(Scheduled::Denied(tc)),
                    Decision::Ask { .. } => scheduled.push(Scheduled::Ask(tc, args_val, decision)),
                }
            }
        }

        let mut results = Vec::new();

        // Phase 2a: Auto 工具按 is_concurrency_safe 分批
        //   连续 concurrency_safe 的并入并发批（buffer_unordered 限并发），
        //   否则各自串行（写类不并行，避免竞争）
        let auto: Vec<(&PendingToolCall, &serde_json::Value, bool)> = scheduled
            .iter()
            .filter_map(|s| match s {
                Scheduled::Auto(tc, args, cs) => Some((*tc, args, *cs)),
                _ => None,
            })
            .collect();

        let mut i = 0;
        while i < auto.len() {
            if auto[i].2 {
                // 收集连续 concurrency_safe 的为一批，并发执行
                let mut j = i;
                while j < auto.len() && auto[j].2 {
                    j += 1;
                }
                let futs: Vec<_> = auto[i..j]
                    .iter()
                    .map(|(tc, args, _)| {
                        self.execute_single_tool(
                            tc.id.clone(),
                            tc.name.clone(),
                            (*args).clone(),
                            working_dir,
                            session_id,
                        )
                    })
                    .collect();
                let batch_results: Vec<(String, ToolResult)> = futures::stream::iter(futs)
                    .buffer_unordered(MAX_TOOL_CONCURRENCY)
                    .collect()
                    .await;
                results.extend(batch_results);
                i = j;
            } else {
                // 串行执行
                let (tc, args, _) = auto[i];
                let r = self
                    .execute_single_tool(
                        tc.id.clone(),
                        tc.name.clone(),
                        (*args).clone(),
                        working_dir,
                        session_id,
                    )
                    .await;
                results.push(r);
                i += 1;
            }
        }

        // Phase 2b: Blocked / Denied / Invalid 即时处理
        for s in &scheduled {
            match s {
                Scheduled::Blocked(tc) => {
                    results.push((
                        tc.id.clone(),
                        ToolResult::error(format!(
                            "Tool '{}' is not allowed in this session",
                            tc.name
                        )),
                    ));
                }
                Scheduled::Denied(tc) => {
                    results.push((
                        tc.id.clone(),
                        ToolResult::error(format!("Permission denied for tool: {}", tc.name)),
                    ));
                }
                Scheduled::Invalid(tc, msg) => {
                    results.push((tc.id.clone(), ToolResult::error(msg.clone())));
                }
                _ => {}
            }
        }

        // Phase 2c: 顺序处理 Ask（需要用户交互，无法并行）
        for s in &scheduled {
            if let Scheduled::Ask(tc, args_val, decision) = s {
                let result = self
                    .handle_ask_permission(session, tc, args_val, working_dir, session_id, decision.clone())
                    .await;
                results.push(result);
            }
        }

        results
    }

    /// 执行单个工具调用。
    /// 从 ToolRegistry 查找工具并执行，传入工作目录和数据库上下文。
    async fn execute_single_tool(
        &self,
        id: String,
        name: String,
        args: serde_json::Value,
        working_dir: &std::path::Path,
        session_id: &str,
    ) -> (String, ToolResult) {
        // PreToolUse hook（对标 Claude Code，工具执行前用户命令可阻止）
        let pre_payload = serde_json::json!({ "tool": &name });
        if let crate::agent::hooks::HookOutcome::Block(msg) = self.hooks
            .run(crate::agent::hooks::HookEvent::PreToolUse, Some(&name), &pre_payload)
            .await
        {
            return (id, ToolResult::error(format!("blocked by PreToolUse hook: {}", msg)));
        }
        let tool = self.tools.get(&name);
        let mut result = match &tool {
            Some(t) => {
                let ctx = ToolContext {
                    working_dir: working_dir.to_path_buf(),
                    session_id: session_id.to_string(),
                    cancel: self.cancel.clone(),
                    progress: self.event_tx.clone(),
                    exec: self.tools.exec_manager(),
                    file_tracker: self.tools.file_tracker(),
                    context_used: self.current_context_used.load(Ordering::Relaxed),
                    context_max: self.max_context_tokens,
                };
                t.execute(args, &ctx).await
            }
            None => ToolResult::error(format!("Unknown tool: {}", name)),
        };
        // 超大输出落盘（对标 Claude Code maxResultSizeChars），避免撑爆上下文窗口。
        // 成功与失败结果**都**截断——失败的 shell_exec（编译错误墙/崩溃转储）输出可能上 MB，
        // 若只截成功，一次失败就能塞满上下文窗口。
        if let Some(t) = &tool {
            let max = t.max_result_chars();
            if result.content.len() > max {
                if let Ok(path) = write_tool_output(&result.content) {
                    let total = result.content.len();
                    let cut = result.content.floor_char_boundary(max);
                    let preview = result.content[..cut].to_string();
                    result.content = format!(
                        "{}\n\n[... truncated ({} chars), full output saved to: {}]",
                        preview,
                        total,
                        path.display()
                    );
                }
            }
        }
        // PostToolUse hook（对标 Claude Code，工具执行后通知）
        let post_payload = serde_json::json!({ "tool": &name, "is_error": result.is_error });
        let _ = self.hooks
            .run(crate::agent::hooks::HookEvent::PostToolUse, Some(&name), &post_payload)
            .await;
        (id, result)
    }

    /// 处理 Ask 权限的工具调用。
    ///
    /// 流程：
    /// 1. 将 PendingApproval 存入 Session，状态设为 WaitingApproval
    /// 2. 广播 PermissionRequired 事件（通知前端弹出审批 UI）
    /// 3. 通过 oneshot channel 等待用户决定（120s 超时）
    /// 4. 用户批准 → 落规则到 PermissionEngine + 执行工具
    /// 5. 用户拒绝 → 返回错误信息
    async fn handle_ask_permission(
        &self,
        session: &Arc<Mutex<Session>>,
        tc: &PendingToolCall,
        args_val: &serde_json::Value,
        working_dir: &std::path::Path,
        session_id: &str,
        decision: Decision,
    ) -> (String, ToolResult) {
        // 从 Ask 决策提取说明/原因/建议，随事件广播给前端/CLI 呈现
        let (message, reason, suggestions) = match &decision {
            Decision::Ask { message, reason, suggestions } => {
                (message.clone(), reason.clone(), suggestions.clone())
            }
            // 非 Ask 决策不应进入此函数，兜底
            _ => ("需要确认".to_string(), DecisionReason::Default, Vec::new()),
        };

        let (approval_tx, approval_rx) = tokio::sync::oneshot::channel::<ApprovalDecision>();
        {
            let mut s = session.lock().await;
            if s.pending_approval.is_some() {
                return (
                    tc.id.clone(),
                    ToolResult::error("Another tool approval is already pending"),
                );
            }
            s.pending_approval = Some(PendingApproval {
                tool_name: tc.name.clone(),
                args: args_val.clone(),
                tx: approval_tx,
            });
            s.set_state(SessionState::WaitingApproval);
        }

        let _ = self.event_tx.send(AgentEvent::PermissionRequired {
            tool_name: tc.name.clone(),
            args: args_val.clone(),
            message,
            reason,
            suggestions,
        });

        // 等待用户审批；取消/超时/通道关闭一律视为 Deny（fail-safe）
        let approval: ApprovalDecision = tokio::select! {
            _ = self.cancel.cancelled() => ApprovalDecision::Deny,
            recv = tokio::time::timeout(Duration::from_secs(120), approval_rx) => match recv {
                Ok(Ok(dec)) => dec,
                _ => ApprovalDecision::Deny,
            },
        };

        {
            let mut s = session.lock().await;
            s.pending_approval = None;
            if s.state == SessionState::WaitingApproval {
                s.set_state(SessionState::Running);
            }
        }

        // 落规则（AllowAlways / DenyAlways 生效，AllowOnce / Deny 无副作用）
        {
            let mut gate = self.permission.lock().await;
            gate.apply_approval(&approval);
        }

        let allowed = matches!(
            approval,
            ApprovalDecision::AllowOnce | ApprovalDecision::AllowAlways { .. }
        );
        if !allowed {
            return (
                tc.id.clone(),
                ToolResult::error(format!("Permission denied for tool: {}", tc.name)),
            );
        }

        let result = match self.tools.get(&tc.name) {
            Some(tool) => {
                let ctx = ToolContext {
                    working_dir: working_dir.to_path_buf(),
                    session_id: session_id.to_string(),
                    cancel: self.cancel.clone(),
                    progress: self.event_tx.clone(),
                    exec: self.tools.exec_manager(),
                    file_tracker: self.tools.file_tracker(),
                    context_used: self.current_context_used.load(Ordering::Relaxed),
                    context_max: self.max_context_tokens,
                };
                tool.execute(args_val.clone(), &ctx).await
            }
            None => ToolResult::error(format!("Unknown tool: {}", tc.name)),
        };
        (tc.id.clone(), result)
    }
}
