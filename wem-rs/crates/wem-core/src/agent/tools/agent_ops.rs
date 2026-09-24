//! Agent 管理工具 — 派发 / 查看 / 控制 / 通信
//!
//! 设计见 docs/agent-loop/05-background-execution.md。工具分四组：
//! 启动（spawn_agent）、查看（list_agents / agent_log）、控制（cancel_agent）、
//! 通信（send_to_agent——双向：主发给子追加指令，子发回主询问或通告结束）。
//!
//! 工具经 ToolContext.agent_control 回调会话域（依赖倒置：tools 域不依赖 sessions
//! 具体类型）。fork_current 也在此（执行体克隆切换）。

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use super::{Tool, ToolCategory, ToolContext, ToolResult, schema_for};

/// agent 管理回调（SessionControl 实现；工具域只认这个面）
#[async_trait]
pub trait AgentControl: Send + Sync {
    /// 派发子 agent（异步返回 agent_id）
    async fn spawn_sub_agent(
        &self,
        session_id: &str,
        task: &str,
        tools: Option<Vec<String>>,
    ) -> Result<String, String>;

    /// 名下子 agent 列表（list_agents 用；渲染为文本，无子 agent 返回 None）
    async fn list_sub_agents(&self, session_id: &str) -> Option<String>;

    /// 终止当前任务（保留子 agent，回待机）
    async fn cancel_sub_agent(&self, session_id: &str, agent_id: &str) -> Result<(), String>;

    /// 释放（完全删除）——腾出池名额
    async fn release_sub_agent(&self, session_id: &str, agent_id: &str) -> Result<(), String>;

    /// fork 当前主 agent 到后台（克隆 runtime 成子 agent，主 agent 让出前台）
    async fn fork_current(&self, session_id: &str) -> Result<String, String>;

    /// agent 间通信（双向）：from → target 的消息。
    /// 主 → 子：追加指令（下个 step 边界看到）；子 → 主：询问或通告结束
    ///（注入主 agent 上下文，带轮次上限——调用方从工具层检查 allowance）
    async fn send_message(
        &self,
        session_id: &str,
        from_id: &str,
        target_id: &str,
        message: &str,
    ) -> Result<(), String>;


    /// 子 agent 存档尾部（agent_log 用）
    async fn agent_log_tail(&self, session_id: &str, agent_id: &str, n: usize) -> Option<String>;
}

// ─── spawn_agent ─────────────────────────────────────────────

#[derive(Deserialize, JsonSchema)]
struct SpawnAgentArgs {
    /// 完整的任务描述（子 agent 的唯一输入——写清楚目标、边界、期望产出格式）
    task: String,
    /// 可用工具名列表（缺省继承当前工具集；子 agent 不能再派发）
    #[serde(default)]
    tools: Option<Vec<String>>,
}

pub struct SpawnAgent;

#[async_trait]
impl Tool for SpawnAgent {
    fn name(&self) -> &str { "spawn_agent" }

    fn description(&self) -> &str {
        "Dispatch a sub agent to execute a task asynchronously. Returns agent_id immediately; \
         the result arrives as a [sub agent ... 完成] message when it finishes"
    }

    fn input_schema(&self) -> serde_json::Value { schema_for::<SpawnAgentArgs>() }

    fn prompt(&self) -> &str {
        "Dispatch a self-contained task to a sub agent that runs in the background with its own context.\n\
         **When to use**: parallelizable investigations (research dependencies, survey APIs, \
         read-and-summarize), or long searches that would crowd your own context.\n\
         The task description is the sub agent's ONLY input — include goal, scope, and the \
         desired output format. It returns its final message to you as the result.\n\
         Track with list_agents; steer with send_to_agent; stop with cancel_agent; \
         release with release_agent. The pool is limited — release agents you no longer \
         need to keep slots free."
    }

    fn category(&self) -> ToolCategory { ToolCategory::AgentControl }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let a = match serde_json::from_value::<SpawnAgentArgs>(args) { Ok(v) => v, Err(e) => return ToolResult::error(format!("参数错误: {e}")) };
        let Some(ctrl) = &ctx.agent_control else {
            return ToolResult::error("agent 管理不可用");
        };
        match ctrl.spawn_sub_agent(&ctx.session_id, &a.task, a.tools).await {
            Ok(id) => ToolResult::ok(format!(
                "Sub agent dispatched: {id} (running). \
                 The result will arrive as a completion message. Use list_agents to check status."
            )),
            Err(e) => ToolResult::error(e),
        }
    }
}

// ─── list_agents ─────────────────────────────────────────────

#[derive(Deserialize, JsonSchema)]
struct ListAgentsArgs {}

pub struct ListAgents;

#[async_trait]
impl Tool for ListAgents {
    fn name(&self) -> &str { "list_agents" }

    fn description(&self) -> &str {
        "List sub agents of this session with their status (running/done/failed/cancelled) and task summaries"
    }

    fn input_schema(&self) -> serde_json::Value { schema_for::<ListAgentsArgs>() }

    fn prompt(&self) -> &str {
        "List the sub agents you dispatched, with status and task summary.\n\
         **When to use**: after spawn_agent to confirm it started; after a completion \
         notice to see what else is running; before spawning when unsure about the concurrency limit."
    }

    fn category(&self) -> ToolCategory { ToolCategory::AgentControl }
    fn is_read_only(&self, _: &serde_json::Value) -> bool { true }

    async fn execute(&self, _args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let Some(ctrl) = &ctx.agent_control else {
            return ToolResult::error("agent 管理不可用");
        };
        match ctrl.list_sub_agents(&ctx.session_id).await {
            Some(list) => ToolResult::ok(list),
            None => ToolResult::ok("No sub agents dispatched yet."),
        }
    }
}

// ─── agent_log ───────────────────────────────────────────────

#[derive(Deserialize, JsonSchema)]
struct AgentLogArgs {
    /// 目标子 agent id（list_agents 可查）
    agent_id: String,
    /// 读存档尾部多少条事件（默认 10）
    #[serde(default = "default_log_n")]
    last: usize,
}

fn default_log_n() -> usize { 10 }

pub struct AgentLog;

#[async_trait]
impl Tool for AgentLog {
    fn name(&self) -> &str { "agent_log" }

    fn description(&self) -> &str {
        "Read the execution archive (tail) of a sub agent — what it did, step by step"
    }

    fn input_schema(&self) -> serde_json::Value { schema_for::<AgentLogArgs>() }

    fn prompt(&self) -> &str {
        "Read a sub agent's execution archive.\n\
         **When to use**: a completion notice's summary is not enough and you need the \
         details (tool calls, intermediate findings) before deciding what to do next."
    }

    fn category(&self) -> ToolCategory { ToolCategory::AgentControl }
    fn is_read_only(&self, _: &serde_json::Value) -> bool { true }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let a = match serde_json::from_value::<AgentLogArgs>(args) { Ok(v) => v, Err(e) => return ToolResult::error(format!("参数错误: {e}")) };
        let Some(ctrl) = &ctx.agent_control else {
            return ToolResult::error("agent 管理不可用");
        };
        match ctrl.agent_log_tail(&ctx.session_id, &a.agent_id, a.last.max(1)).await {
            Some(log) => ToolResult::ok(log),
            None => ToolResult::error(format!("子 agent {} 无存档", a.agent_id)),
        }
    }
}

// ─── cancel_agent ────────────────────────────────────────────

#[derive(Deserialize, JsonSchema)]
struct CancelAgentArgs {
    agent_id: String,
}

pub struct CancelAgent;

#[async_trait]
impl Tool for CancelAgent {
    fn name(&self) -> &str { "cancel_agent" }

    fn description(&self) -> &str { "Terminate a running sub agent by id" }

    fn input_schema(&self) -> serde_json::Value { schema_for::<CancelAgentArgs>() }

    fn prompt(&self) -> &str {
        "Terminate a running sub agent.\n\
         **When to use**: the task became irrelevant, or it is stuck, or you need to \
         free a concurrency slot. The agent's partial archive remains readable via agent_log."
    }

    fn category(&self) -> ToolCategory { ToolCategory::AgentControl }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let a = match serde_json::from_value::<CancelAgentArgs>(args) { Ok(v) => v, Err(e) => return ToolResult::error(format!("参数错误: {e}")) };
        let Some(ctrl) = &ctx.agent_control else {
            return ToolResult::error("agent 管理不可用");
        };
        match ctrl.cancel_sub_agent(&ctx.session_id, &a.agent_id).await {
            Ok(()) => ToolResult::ok(format!("Sub agent {} cancelled.", a.agent_id)),
            Err(e) => ToolResult::error(e),
        }
    }
}

// ─── fork_current ────────────────────────────────────────────

#[derive(Deserialize, JsonSchema)]
struct ForkCurrentArgs {}

pub struct ForkCurrent;

#[async_trait]
impl Tool for ForkCurrent {
    fn name(&self) -> &str { "fork_current" }

    fn description(&self) -> &str {
        "Fork the current task to a background sub agent (frees the foreground for new input)"
    }

    fn input_schema(&self) -> serde_json::Value { schema_for::<ForkCurrentArgs>() }

    fn prompt(&self) -> &str {
        "Fork your current work to a background sub agent and free yourself for new input.\n\
         **When to use**: the task at hand is too long, and you want to hand it off so you \
         become available again. The sub agent continues from a snapshot of your current context."
    }

    fn category(&self) -> ToolCategory { ToolCategory::AgentControl }

    async fn execute(&self, _args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let Some(ctrl) = &ctx.agent_control else {
            return ToolResult::error("agent 管理不可用");
        };
        match ctrl.fork_current(&ctx.session_id).await {
            Ok(id) => ToolResult::ok(format!(
                "Forked to sub agent {id}. You are now free for new input."
            )),
            Err(e) => ToolResult::error(e),
        }
    }
}

// ─── release_agent ───────────────────────────────────────────

#[derive(Deserialize, JsonSchema)]
struct ReleaseAgentArgs {
    agent_id: String,
}

pub struct ReleaseAgent;

#[async_trait]
impl Tool for ReleaseAgent {
    fn name(&self) -> &str { "release_agent" }

    fn description(&self) -> &str {
        "Permanently delete a sub agent (frees a slot in the agent pool)"
    }

    fn input_schema(&self) -> serde_json::Value { schema_for::<ReleaseAgentArgs>() }

    fn prompt(&self) -> &str {
        "Permanently delete a sub agent and free its slot in the agent pool (limited to a few slots).\n\
         **When to use**: a sub agent is no longer needed. Prefer this over letting idle agents \
         accumulate — the pool is a scarce resource, release agents you won't reuse."
    }

    fn category(&self) -> ToolCategory { ToolCategory::AgentControl }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let a = match serde_json::from_value::<ReleaseAgentArgs>(args) { Ok(v) => v, Err(e) => return ToolResult::error(format!("参数错误: {e}")) };
        let Some(ctrl) = &ctx.agent_control else {
            return ToolResult::error("agent 管理不可用");
        };
        match ctrl.release_sub_agent(&ctx.session_id, &a.agent_id).await {
            Ok(()) => ToolResult::ok(format!("Sub agent {} released.", a.agent_id)),
            Err(e) => ToolResult::error(e),
        }
    }
}

// ─── send_to_agent（双向通信）────────────────────────────────

#[derive(Deserialize, JsonSchema)]
struct SendToAgentArgs {
    /// 目标 agent id：主 agent 发给子 agent（追加指令）；子 agent 发回 "main"（询问 / 通告结束）
    target_id: String,
    /// 消息内容（接收方在下一个决策边界读到，不打断当前执行）
    message: String,
}

pub struct SendToAgent;

#[async_trait]
impl Tool for SendToAgent {
    fn name(&self) -> &str { "send_to_agent" }

    fn description(&self) -> &str {
        "Send a message to another agent: the main agent steers a sub agent (instruction read at \
         its next decision boundary); a sub agent asks the main agent a blocking question or \
         announces its completion"
    }

    fn input_schema(&self) -> serde_json::Value { schema_for::<SendToAgentArgs>() }

    fn prompt(&self) -> &str {
        "Send a message to another agent in this session. Direction depends on who you are:\n\
         - Main agent → sub agent id: mid-course correction ('skip the benchmarks'). \
         Does NOT interrupt the current step — read at the next decision boundary.\n\
         - Sub agent → 'main': ask a blocking question when genuinely stuck (ambiguous \
         requirement, destructive action, missing credentials), or announce your task is \
         finished.\n\
         The reply (if any) arrives at your next decision boundary."
    }

    fn category(&self) -> ToolCategory { ToolCategory::AgentControl }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let a = match serde_json::from_value::<SendToAgentArgs>(args) { Ok(v) => v, Err(e) => return ToolResult::error(format!("参数错误: {e}")) };
        let Some(ctrl) = &ctx.agent_control else {
            return ToolResult::error("agent 管理不可用");
        };
        match ctrl.send_message(&ctx.session_id, &ctx.agent_id, &a.target_id, &a.message).await {
            Ok(()) => ToolResult::ok(format!("Message queued for agent {}.", a.target_id)),
            Err(e) => ToolResult::error(e),
        }
    }
}

// ─── 注册 ────────────────────────────────────────────────────

pub fn register_all(reg: &mut super::registry::ToolRegistry) {
    reg.register(std::sync::Arc::new(SpawnAgent));
    reg.register(std::sync::Arc::new(ListAgents));
    reg.register(std::sync::Arc::new(AgentLog));
    reg.register(std::sync::Arc::new(CancelAgent));
    reg.register(std::sync::Arc::new(ReleaseAgent));
    reg.register(std::sync::Arc::new(ForkCurrent));
    reg.register(std::sync::Arc::new(SendToAgent));
}
