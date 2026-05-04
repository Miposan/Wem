//! Agentic Loop — 编排核心
//!
//! 驱动 "LLM 思考 → 工具调用 → 结果反馈 → 再思考" 的循环。
//!
//! 设计要点：
//! - 同一轮中的多个工具调用并行执行（无数据依赖）
//! - Provider 调用带重试（指数退避）
//! - 上下文管理分层：先截断 tool result，再 LLM 摘要

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use futures::{StreamExt, future::join_all};
use tokio::sync::Mutex;

use crate::agent::context::ContextManager;
use crate::agent::permission::PermissionGate;
use crate::agent::prompt::PromptAssembly;
use crate::agent::provider::{ContentBlock, Message, Provider, StreamEvent, ToolDef};
use crate::agent::retry::{self, RetryPolicy};
use crate::agent::session::{AgentEvent, PendingApproval, Phase, Session, SessionState};
use crate::agent::tools::{ToolContext, ToolRegistry, ToolResult};
use crate::repo::Db;

pub struct AgentLoop {
    provider: Arc<dyn Provider>,
    tools: Arc<ToolRegistry>,
    permission: Arc<Mutex<PermissionGate>>,
    prompt_assembly: PromptAssembly,
    context_manager: ContextManager,
    retry_policy: RetryPolicy,
    db: Option<Db>,
    event_tx: tokio::sync::broadcast::Sender<AgentEvent>,
    cancel: tokio_util::sync::CancellationToken,
    persist_fn: Arc<dyn Fn(&str, &[Message]) + Send + Sync>,
}

struct PendingToolCall {
    id: String,
    name: String,
    args_json: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopPhase {
    Initializing,
    PreparingTurn,
    StreamingModel,
    ExecutingTools,
    Completed,
    Cancelled,
    Failed,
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

struct TurnInput {
    model: String,
    system: String,
    tool_defs: Vec<ToolDef>,
    allowed_tools: Vec<String>,
    working_dir: std::path::PathBuf,
    messages: Vec<Message>,
    temperature: f32,
}

struct ModelOutput {
    text_response: String,
    tool_calls: Vec<PendingToolCall>,
}

impl AgentLoop {
    pub fn new(
        provider: Arc<dyn Provider>,
        tools: Arc<ToolRegistry>,
        event_tx: tokio::sync::broadcast::Sender<AgentEvent>,
        cancel: tokio_util::sync::CancellationToken,
        max_context_tokens: u32,
        db: Option<Db>,
        persist_fn: Arc<dyn Fn(&str, &[Message]) + Send + Sync>,
    ) -> Self {
        Self {
            provider,
            tools,
            permission: Arc::new(Mutex::new(PermissionGate::new())),
            prompt_assembly: PromptAssembly::new(),
            context_manager: ContextManager::new(max_context_tokens),
            retry_policy: RetryPolicy::default(),
            db,
            event_tx,
            cancel,
            persist_fn,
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

    pub async fn run(&self, session: &Arc<Mutex<Session>>, user_msg: String) -> Result<(), AgentError> {
        let mut phase = LoopPhase::Initializing;

        let (session_id, max_steps) = {
            let mut s = session.lock().await;
            s.push_message(Message::user(user_msg));
            s.set_state(SessionState::Running);
            (s.id.clone(), s.config.max_steps)
        };
        self.persist(&session_id, session).await;

        self.advance_phase(&mut phase, LoopPhase::PreparingTurn)?;

        for step in 0..max_steps {
            if self.cancel.is_cancelled() {
                self.advance_phase(&mut phase, LoopPhase::Cancelled)?;
                self.finish_completed(session).await;
                return Ok(());
            }

            let turn = self.prepare_turn(session).await;

            let _ = self.event_tx.send(AgentEvent::StepProgress { step, max_steps });

            self.advance_phase(&mut phase, LoopPhase::StreamingModel)?;
            let output = match self.stream_model_response(&turn).await {
                Ok(output) => output,
                Err(e) => {
                    self.advance_phase(&mut phase, LoopPhase::Failed)?;
                    return Err(self.fail_session(session, e).await);
                }
            };

            self.persist_assistant_message(session, &output).await;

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

            self.persist_tool_results(session, results).await;
            self.persist(&session_id, session).await;
            self.advance_phase(&mut phase, LoopPhase::PreparingTurn)?;
        }

        self.advance_phase(&mut phase, LoopPhase::Completed)?;
        self.finish_max_steps(session).await;
        Ok(())
    }

    async fn prepare_turn(&self, session: &Arc<Mutex<Session>>) -> TurnInput {
        let (model, system, tool_defs, allowed_tools, working_dir, mut messages, temperature) = {
            let s = session.lock().await;
            let system = self.prompt_assembly.build(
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

        // 第一层：截断过长的 tool result（零成本）
        ContextManager::truncate_tool_results(&mut messages);

        // 第二层：LLM 摘要（如果截断后仍超限）
        let sys_tokens = ContextManager::estimate_tokens(&[Message::assistant(&system)]);
        if self.context_manager.needs_compression(&messages, sys_tokens) {
            let _ = self
                .context_manager
                .compress(
                    &mut messages,
                    &system,
                    self.provider.as_ref(),
                    Some(model.as_str()),
                )
                .await;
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

    async fn stream_model_response(&self, turn: &TurnInput) -> Result<ModelOutput, AgentError> {
        let provider = self.provider.clone();
        let system = turn.system.clone();
        let messages = turn.messages.clone();
        let tool_defs = turn.tool_defs.clone();
        let temperature = turn.temperature;
        let model = turn.model.clone();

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

        while let Some(event_result) = stream.next().await {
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
                StreamEvent::Done { .. } => break,
            }
        }

        Ok(ModelOutput {
            text_response,
            tool_calls,
        })
    }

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

    async fn persist_tool_results(
        &self,
        session: &Arc<Mutex<Session>>,
        results: Vec<(String, ToolResult)>,
    ) {
        let mut s = session.lock().await;
        for (tc_id, result) in results {
            s.push_message(Message::tool_result(
                tc_id.clone(),
                result.content.clone(),
                result.is_error,
            ));
            let summary = if result.is_error {
                format!("Error: {}", &result.content[..result.content.len().min(200)])
            } else {
                result.content[..result.content.len().min(200)].to_string()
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

    async fn finish_max_steps(&self, session: &Arc<Mutex<Session>>) {
        let mut s = session.lock().await;
        s.push_message(Message::assistant("Reached max steps limit."));
        s.finish_request();
        s.set_state(SessionState::Completed);
        let _ = self.event_tx.send(AgentEvent::Done);
    }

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

    /// 并行执行工具调用。
    ///
    /// 同一轮中 LLM 可能返回多个 tool_call（比如同时读几个文件），
    /// 它们之间没有数据依赖，可以并行执行。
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

        // Phase 1: 权限检查（快，顺序执行）
        enum Scheduled<'a> {
            Auto(&'a PendingToolCall, serde_json::Value),
            Ask(&'a PendingToolCall, serde_json::Value),
            Denied(&'a PendingToolCall),
            Blocked(&'a PendingToolCall),
        }

        let mut scheduled = Vec::with_capacity(tool_calls.len());
        {
            let mut gate = self.permission.lock().await;
            for tc in tool_calls {
                let args_val: serde_json::Value = serde_json::from_str(&tc.args_json)
                    .unwrap_or(serde_json::Value::Null);

                let _ = self.event_tx.send(AgentEvent::ToolCallBegin {
                    id: tc.id.clone(),
                    name: tc.name.clone(),
                    args: args_val.clone(),
                });

                if restricted && !allowed_set.contains(tc.name.as_str()) {
                    scheduled.push(Scheduled::Blocked(tc));
                    continue;
                }

                match gate.check_with_cache(&tc.name, &args_val) {
                    crate::agent::permission::Permission::Auto => {
                        scheduled.push(Scheduled::Auto(tc, args_val));
                    }
                    crate::agent::permission::Permission::Deny => {
                        scheduled.push(Scheduled::Denied(tc));
                    }
                    crate::agent::permission::Permission::Ask => {
                        scheduled.push(Scheduled::Ask(tc, args_val));
                    }
                }
            }
        }

        let mut results = Vec::new();

        // Phase 2a: 并行执行 Auto 工具
        let auto_futures: Vec<_> = scheduled
            .iter()
            .filter_map(|s| match s {
                Scheduled::Auto(tc, args) => Some(self.execute_single_tool(
                    tc.id.clone(),
                    tc.name.clone(),
                    args.clone(),
                    working_dir,
                    session_id,
                )),
                _ => None,
            })
            .collect();

        if !auto_futures.is_empty() {
            let auto_results = join_all(auto_futures).await;
            results.extend(auto_results);
        }

        // Phase 2b: 即时处理 Blocked / Denied
        for s in &scheduled {
            match s {
                Scheduled::Blocked(tc) => {
                    results.push((
                        tc.id.clone(),
                        ToolResult::error(format!("Tool '{}' is not allowed in this session", tc.name)),
                    ));
                }
                Scheduled::Denied(tc) => {
                    results.push((
                        tc.id.clone(),
                        ToolResult::error(format!("Permission denied for tool: {}", tc.name)),
                    ));
                }
                _ => {}
            }
        }

        // Phase 2c: 顺序处理 Ask（需要用户交互，无法并行）
        for s in &scheduled {
            if let Scheduled::Ask(tc, args_val) = s {
                let result = self
                    .handle_ask_permission(session, tc, args_val, working_dir, session_id)
                    .await;
                results.push(result);
            }
        }

        results
    }

    /// 执行单个工具调用，返回 (tool_call_id, result)。
    async fn execute_single_tool(
        &self,
        id: String,
        name: String,
        args: serde_json::Value,
        working_dir: &std::path::Path,
        session_id: &str,
    ) -> (String, ToolResult) {
        let result = match self.tools.get(&name) {
            Some(tool) => {
                let ctx = ToolContext {
                    working_dir: working_dir.to_path_buf(),
                    session_id: session_id.to_string(),
                    db: self.db.clone(),
                };
                tool.execute(args, &ctx).await
            }
            None => ToolResult::error(format!("Unknown tool: {}", name)),
        };
        (id, result)
    }

    /// 处理 Ask 权限：暂停等待用户审批，审批通过后执行工具。
    async fn handle_ask_permission(
        &self,
        session: &Arc<Mutex<Session>>,
        tc: &PendingToolCall,
        args_val: &serde_json::Value,
        working_dir: &std::path::Path,
        session_id: &str,
    ) -> (String, ToolResult) {
        let (approval_tx, approval_rx) = tokio::sync::oneshot::channel::<bool>();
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
        });

        let approval_result = tokio::select! {
            _ = self.cancel.cancelled() => {
                Err("Session cancelled while waiting for tool approval".to_string())
            }
            recv = tokio::time::timeout(Duration::from_secs(120), approval_rx) => {
                match recv {
                    Ok(Ok(approved)) => Ok(approved),
                    Ok(Err(_)) => Err("Approval response channel closed".to_string()),
                    Err(_) => Err("Tool approval timed out".to_string()),
                }
            }
        };

        {
            let mut s = session.lock().await;
            s.pending_approval = None;
            if s.state == SessionState::WaitingApproval {
                s.set_state(SessionState::Running);
            }
        }

        match approval_result {
            Ok(true) => {
                {
                    let mut gate = self.permission.lock().await;
                    gate.approve(&tc.name, args_val);
                }
                let result = match self.tools.get(&tc.name) {
                    Some(tool) => {
                        let ctx = ToolContext {
                            working_dir: working_dir.to_path_buf(),
                            session_id: session_id.to_string(),
                            db: self.db.clone(),
                        };
                        tool.execute(args_val.clone(), &ctx).await
                    }
                    None => ToolResult::error(format!("Unknown tool: {}", tc.name)),
                };
                (tc.id.clone(), result)
            }
            Ok(false) => (
                tc.id.clone(),
                ToolResult::error(format!("Permission denied for tool: {}", tc.name)),
            ),
            Err(message) => (tc.id.clone(), ToolResult::error(message)),
        }
    }
}
