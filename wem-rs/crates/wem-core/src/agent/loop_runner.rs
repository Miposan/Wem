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

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

use futures::StreamExt;
use tokio::sync::Mutex;

use crate::agent::compressor::ContextManager;
use crate::agent::model_registry::ModelRegistry;
use crate::agent::permission::PermissionEngine;
use crate::agent::prompt;
use crate::agent::provider::{ContentBlock, Message, Role, StreamEvent, TokenUsage, ToolDef};
use crate::agent::retry::{self, RetryPolicy};
use wem_protocol::event::{AgentEvent, Phase, SessionState};

use crate::agent::chat_room::events::{ChatRoomEvent, TurnEndReason};
use crate::agent::chat_room::{ChatRoom, MAIN_ACTOR, USER_ACTOR};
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

/// 房间事件写入回调（RoomManager 注入：room_id + actor + 事件 → append-only 落库）。
/// 唯一写入路径：首条用户消息在回调内部触发房间物化。
pub type PersistFn = Arc<dyn Fn(&str, &str, ChatRoomEvent) + Send + Sync>;

/// AgentLoop 的外部依赖集（daemon 组装一次，AgentLoop 每次会话消息创建时领取）
pub struct AgentLoopDeps {
    /// 模型路由表（模型名 → 端点 provider）
    pub registry: Arc<ModelRegistry>,
    /// 工具注册表，按名称查找工具
    pub tools: Arc<ToolRegistry>,
    /// 事件广播发送端（流式推给客户端）
    pub event_tx: tokio::sync::broadcast::Sender<AgentEvent>,
    /// 取消令牌，用于中断循环
    pub cancel: tokio_util::sync::CancellationToken,
    /// 上下文窗口上限（状态栏 context% 显示用）
    pub max_context_tokens: u32,
    /// 房间事件写入回调（append-only）
    pub persist_fn: PersistFn,
    /// 权限引擎（deny/ask 黑名单 + 危险路径保护）
    pub permission: Arc<Mutex<PermissionEngine>>,
    /// 生命周期 hooks（PreToolUse/PostToolUse）
    pub hooks: crate::agent::hooks::HookEngine,
    /// 全局统计聚合器（跨 session 累计）
    pub stats: Arc<crate::agent::stats::AgentStats>,
    /// 会话运行时状态（审批等待 / 请求去重）
    pub runtime: Arc<Mutex<crate::agent::chat_room::AgentRuntime>>,
}

pub struct AgentLoop {
    registry: Arc<ModelRegistry>,
    pub(crate) tools: Arc<ToolRegistry>,
    pub(crate) permission: Arc<Mutex<PermissionEngine>>,
    context_manager: ContextManager,   // 上下文窗口管理器（截断 + 压缩）
    pub(crate) max_context_tokens: u32,
    retry_policy: RetryPolicy,         // LLM 调用重试策略
    pub(crate) event_tx: tokio::sync::broadcast::Sender<AgentEvent>,
    pub(crate) cancel: tokio_util::sync::CancellationToken,
    persist_fn: PersistFn,
    pub(crate) hooks: crate::agent::hooks::HookEngine,
    /// 当前会话上下文用量（token），每轮更新，get_context_remaining 用
    pub(crate) current_context_used: AtomicU32,
    stats: Arc<crate::agent::stats::AgentStats>,
    pub(crate) runtime: Arc<Mutex<crate::agent::chat_room::AgentRuntime>>,
}

/// LLM 返回的待执行工具调用
pub(crate) struct PendingToolCall {
    pub(crate) id: String,           // tool_use_id，用于将工具结果与调用配对
    pub(crate) name: String,         // 工具名称
    pub(crate) args_json: String,    // 工具参数的 JSON 字符串（可能跨多个 delta 片段拼接）
}

/// 内核阶段状态机：转换必须遵循有向图，防止非法跳转。
/// 直接用协议层 [`Phase`]（不设独立内核枚举，避免重复类型 + 样板转换）。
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
    pub fn new(deps: AgentLoopDeps) -> Self {
        let AgentLoopDeps {
            registry,
            tools,
            event_tx,
            cancel,
            max_context_tokens,
            persist_fn,
            permission,
            hooks,
            stats,
            runtime,
        } = deps;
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
    pub async fn run(&self, room: &Arc<Mutex<ChatRoom>>, user_msg: String) -> Result<(), AgentError> {
        let mut phase = Phase::Initializing;

        let room_id = {
            let mut r = room.lock().await;
            let msg = Message::user(user_msg);
            // 事件追加（首条用户消息在回调内部触发房间物化）+ 内存派生缓存
            (self.persist_fn)(&r.id, USER_ACTOR, ChatRoomEvent::Message { message: msg.clone() });
            r.push_message(msg);
            self.runtime.lock().await.set_state(SessionState::Running);
            r.id.clone()
        };
        (self.persist_fn)(&room_id, MAIN_ACTOR, ChatRoomEvent::TurnStart);

        self.advance_phase(&mut phase, Phase::PreparingTurn)?;

        // 不限执行步数：靠"模型不再调用工具"结束（编码 agent 不设硬上限）。
        // 但加**连续失败保护**：模型持续产生失败工具调用（调错工具/坏参数/路径不存在）
        // 会无限重试烧 token——连续 N 轮全失败即终止（对标 Codex guardian/rollout 兜底）。
        let mut step = 0u32;
        let mut consecutive_failures = 0u32;
        loop {
            if self.cancel.is_cancelled() {
                (self.persist_fn)(&room_id, MAIN_ACTOR, ChatRoomEvent::TurnEnd { reason: TurnEndReason::Aborted });
                self.advance_phase(&mut phase, Phase::Cancelled)?;
                self.finish_completed().await;
                self.stats.record_cancelled();
                return Ok(());
            }

            let turn = self.prepare_turn(room).await;
            // 记录当前上下文用量（get_context_remaining 等工具据此自查剩余预算）
            self.current_context_used
                .store(ContextManager::estimate_tokens(&turn.messages), Ordering::Relaxed);

            // max_steps = 0 表示不限（UI 只显示当前 step）
            let _ = self.event_tx.send(AgentEvent::StepProgress { step, max_steps: 0 });
            step += 1;
            self.stats.record_turn();

            self.advance_phase(&mut phase, Phase::StreamingModel)?;
            let output = match self.stream_model_response(&turn).await {
                Ok(output) => output,
                Err(e) => {
                    (self.persist_fn)(&room_id, MAIN_ACTOR, ChatRoomEvent::TurnEnd { reason: TurnEndReason::Failed });
                    self.advance_phase(&mut phase, Phase::Failed)?;
                    return Err(self.fail_session(e).await);
                }
            };

            self.persist_assistant_message(room, &output).await;

            // 流式被 Ctrl+C 中断（select 分支提前 break）：不再执行工具，直接收尾
            if self.cancel.is_cancelled() {
                (self.persist_fn)(&room_id, MAIN_ACTOR, ChatRoomEvent::TurnEnd { reason: TurnEndReason::Aborted });
                self.advance_phase(&mut phase, Phase::Cancelled)?;
                self.finish_completed().await;
                self.stats.record_cancelled();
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
                self.stats.record_tokens(u.input_tokens as u64, u.output_tokens as u64);
            }

            if output.tool_calls.is_empty() {
                (self.persist_fn)(&room_id, MAIN_ACTOR, ChatRoomEvent::TurnEnd { reason: TurnEndReason::Completed });
                self.advance_phase(&mut phase, Phase::Completed)?;
                self.finish_completed().await;
                self.stats.record_completed();
                return Ok(());
            }

            self.advance_phase(&mut phase, Phase::ExecutingTools)?;
            let results = self
                .execute_tools(
                    room,
                    &output.tool_calls,
                    &turn.allowed_tools,
                    &turn.working_dir,
                    &room_id,
                )
                .await;
            // Anthropic 协议要求 tool_result 与 tool_use **同序**：execute_tools 并发执行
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
                self.persist_tool_results(room, &room_id, results).await;
                (self.persist_fn)(&room_id, MAIN_ACTOR, ChatRoomEvent::TurnEnd { reason: TurnEndReason::Failed });
                self.advance_phase(&mut phase, Phase::Failed)?;
                return Err(self.fail_session(
                    AgentError::ProviderError(format!(
                        "已停止：连续 {} 轮工具调用全部失败（模型可能陷入错误循环）",
                        MAX_CONSECUTIVE_TOOL_FAILURES
                    )),
                )
                .await);
            }

            self.persist_tool_results(room, &room_id, results).await;
            self.advance_phase(&mut phase, Phase::PreparingTurn)?;
        }
    }

    /// 准备一轮 LLM 调用的输入。
    ///
    /// 1. 锁定 room，构建 system prompt（含 workspace 注入）
    /// 2. 第一层压缩：截断过长的 tool result（零成本）
    /// 3. 第二层压缩：如果截断后仍超限，用 LLM 生成摘要（追加 boundary，不改写历史）
    async fn prepare_turn(&self, room: &Arc<Mutex<ChatRoom>>) -> TurnInput {
        let (model, system, tool_defs, allowed_tools, working_dir, mut messages, temperature) = {
            let s = room.lock().await;
            let system = prompt::build_system_prompt(
                &self.runtime.lock().await.config.allowed_tools,
                &self.tools,
                &self.runtime.lock().await.config.working_dir,
                self.runtime.lock().await.config.system_prompt_override.as_deref(),
                Some(&self.runtime.lock().await.user_context),
            );
            let tool_defs = self.tools.tool_defs(&self.runtime.lock().await.config.allowed_tools);
            let temperature = self.runtime.lock().await.config.temperature;
            let messages = s.messages.clone();
            (
                self.runtime.lock().await.config.model.clone(),
                system,
                tool_defs,
                self.runtime.lock().await.config.allowed_tools.clone(),
                self.runtime.lock().await.config.working_dir.clone(),
                messages,
                temperature,
            )
        };

        // 第一层：截断过长的 tool result（零成本；阈值随上下文窗口动态调整）
        self.context_manager.truncate_tool_results(&mut messages);

        // 第二层：LLM 摘要（如果截断后仍超限；按房间 model 路由到对应端点）。
        // 压缩不改写历史：摘要作为 CompactBoundary 事件追加（事件流真相），
        // 内存派生缓存刷新为「摘要 + 保留尾部」。
        let sys_tokens = ContextManager::estimate_tokens(&[Message::assistant(&system)]);
        if self.context_manager.needs_compression(&messages, sys_tokens)
            && let Some(entry) = self.registry.resolve(&model)
                && let Some(outcome) = self
                    .context_manager
                    .compress(&messages, &system, entry.provider.as_ref(), Some(model.as_str()))
                    .await
            {
                let room_id = room.lock().await.id.clone();
                (self.persist_fn)(&room_id, MAIN_ACTOR, ChatRoomEvent::CompactBoundary {
                    agent_id: None,
                    summary: outcome.summary.clone(),
                });
                let retained_tail = outcome.derived[1..].to_vec();
                let mut r = room.lock().await;
                r.apply_compact(outcome.summary, retained_tail);
                messages = r.messages.clone();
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

    /// 将 LLM 的回复（文本 + 工具调用）写入房间历史（事件追加 + 内存缓存）。
    async fn persist_assistant_message(&self, room: &Arc<Mutex<ChatRoom>>, output: &ModelOutput) {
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

        let msg = Message {
            role: crate::agent::provider::Role::Assistant,
            content: content_blocks,
        };
        let room_id = room.lock().await.id.clone();
        (self.persist_fn)(&room_id, MAIN_ACTOR, ChatRoomEvent::Message { message: msg.clone() });
        room.lock().await.push_message(msg);
    }

    /// 将工具执行结果写入房间历史（事件追加 + 内存缓存），并发送结果摘要事件。
    ///
    /// **Anthropic 协议**：assistant 消息的多个 `tool_use` 后，必须紧跟**一条**
    /// user 消息含全部对应 `tool_result`（不能拆成多条）——deepseek-anthropic 端点严格执行。
    /// tool_result 是 agent 干活的产物，actor 记 main。
    async fn persist_tool_results(
        &self,
        room: &Arc<Mutex<ChatRoom>>,
        room_id: &str,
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
            let msg = Message { role: Role::User, content };
            (self.persist_fn)(room_id, MAIN_ACTOR, ChatRoomEvent::Message { message: msg.clone() });
            room.lock().await.push_message(msg);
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

    async fn finish_completed(&self) {
        self.runtime.lock().await.finish_request();
        self.runtime.lock().await.set_state(SessionState::Completed);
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
