//! Agent 工具 — 子 agent 的模型侧界面（归属会话域）
//!
//! 七个工具：spawn_agent（创建）、agent_list（查询）、send_to_sub_agent（主→子）、
//! send_to_main（子→主）、fork_current（fork 出生）、release_agent（释放池位）、
//! source_set_enabled（可选来源渐进披露）。模型切换是人工操作（TUI 的 /model
//! 按观察目标路由），不做成工具——换模型是人对运行现场的干预，不是 agent
//! 之间的事
//!
//! 子 Agent 不在 task 域：task_list / task_output / task_terminate 只服务
//! shell 域（后台命令）。子 Agent 是对话伙伴——发现用 agent_list，
//! 续聊用 send_to_sub_agent，释放用 release_agent，结果由 send_to_main 交回。
//!
//! 这些是 Agent 运行时协议操作：实现复用工具执行链，但子 Agent 本体由会话域管理，
//! 不作为工具来源安装。回调在构造时捕获，不经 ToolContext。

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;

use crate::agent::tools::{Tool, ToolContext, ToolResult, parse_tool_args, schema_for};

/// agent 管理回调（SessionControl 实现；工具域只认这个面）
#[async_trait]
pub trait AgentControl: Send + Sync {
    /// 派发子 agent（异步返回 agent_id）
    async fn spawn_sub_agent(
        &self,
        session_id: &str,
        task: &str,
        tools: Option<Vec<String>>,
        name: Option<String>,
    ) -> Result<String, String>;

    /// 复制 agent：上下文克隆自调用方此刻的现场。与 spawn 同一条造人路径，
    /// 只差起点上下文与身份段（复制 agent 没有派发能力，也拿不到用户通道）
    async fn spawn_copy_agent(
        &self,
        session_id: &str,
        task: &str,
        tools: Option<Vec<String>>,
        name: Option<String>,
    ) -> Result<String, String>;

    /// 释放（完全删除）——腾出池名额
    async fn release_sub_agent(&self, session_id: &str, agent_id: &str) -> Result<(), String>;

    /// fork 当前主 agent 到后台（克隆 runtime 成子 agent，主 agent 让出前台）
    async fn fork_current(&self, session_id: &str) -> Result<String, String>;

    /// 主 → 子：派遣、追加指令或唤醒；目标状态由会话域透明处理。
    async fn send_to_sub_agent(
        &self,
        session_id: &str,
        target_id: &str,
        message: &str,
    ) -> Result<(), String>;

    /// 子 → 主：提问、汇报或通告结束。
    async fn send_to_main(
        &self,
        session_id: &str,
        from_id: &str,
        message: &str,
    ) -> Result<(), String>;

    /// 启用或禁用当前 Agent 的可选来源；下一个 Step 的工具声明面生效。
    async fn set_source_enabled(
        &self,
        session_id: &str,
        agent_id: &str,
        source_id: &str,
        enabled: bool,
    ) -> Result<(), String>;

    /// 列出本会话的子 Agent（agent 域的查询面；不含后台命令与进程）
    async fn list_agents(
        &self,
        session_id: &str,
    ) -> Result<Vec<wem_protocol::wire::agent::session::RosterEntry>, String>;

    /// 子 agent 池占用（已用, 上限）。agent_list 据此在接近上限时提醒释放——
    /// 提醒只在模型主动看名单时出现，不打断它的工作
    async fn agent_pool_usage(&self, session_id: &str) -> Result<(usize, usize), String>;
}

// ─── spawn_agent ─────────────────────────────────────────────

/// spawn_agent 的起点上下文。两种起点共用同一条造人路径，只差初始上下文与身份段
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SpawnOrigin {
    /// 白纸：只拿到任务书
    #[default]
    Fresh,
    /// 复制：克隆调用方此刻的完整上下文（全量继承、不裁剪、不重排），任务书接在后面
    Copy,
}

#[derive(Deserialize, JsonSchema)]
struct SpawnAgentArgs {
    /// 完整的任务描述（子 agent 的唯一输入——写清楚目标、边界、期望产出格式）
    task: String,
    /// 给这个子 agent 起个简短名字（2–6 词，如「文档审计」）——TUI 执行单元条、
    /// roster 与 agent_list 都显示它，之后可用它代替 id 寻址（send_to_sub_agent /
    /// release_agent）。本会话内需唯一；省略则无名字，只能按 id 寻址
    #[serde(default)]
    name: Option<String>,
    /// 可用工具名列表（缺省继承当前工具集；子 agent 不能再派发）
    #[serde(default)]
    tools: Option<Vec<String>>,
    /// 起点上下文：fresh（默认）从零开始，只给任务书；copy 克隆你此刻的完整
    /// 上下文，适合「这项活依赖我现在已经查到的现场」——省掉重复探索，
    /// 代价是它要装下你这份历史
    #[serde(default)]
    origin: SpawnOrigin,
}

pub struct SpawnAgent {
    control: std::sync::Arc<dyn AgentControl>,
}

#[async_trait]
impl Tool for SpawnAgent {
    fn name(&self) -> &str {
        "spawn_agent"
    }

    fn description(&self) -> &str {
        "Dispatch a sub agent to execute a task asynchronously. Returns agent_id immediately; \
        the complete result message arrives through send_to_main when it finishes"
    }

    fn input_schema(&self) -> serde_json::Value {
        schema_for::<SpawnAgentArgs>()
    }

    fn prompt(&self) -> &str {
        "Dispatch a self-contained task to a sub agent that runs in the background with its own context.\n\
         **When to use**: parallelizable investigations (research dependencies, survey APIs, \
         read-and-summarize), or long searches that would crowd your own context.\n\
         **Prefer origin=copy when the work depends on what you already know**: a task that needs \
         the files you just read, the plan you just formed, or the diagnosis you just reached. \
         The copy inherits your full context and starts immediately instead of re-exploring; \
         it costs context window, not money (your shared prefix is cached). Keep origin=fresh \
         for genuinely independent work — a copy inherits your assumptions along with your facts.\n\
         The task description is the sub agent's ONLY input — include goal, scope, and the \
         desired output format. Pass a short `name` (2–6 words) so you and the user can tell \
         this agent apart from its siblings — it shows on the task bar and in messages, and you \
        can address the agent by that name later. It must send its complete result through \
        send_to_main; do not ask sub agents to write extra report files.\n\
         Track it with agent_list; steer it with send_to_sub_agent; free its slot with \
         release_agent. The pool is limited — release agents you won't reuse."
    }

    fn summary(&self, _args: &serde_json::Value, result: &ToolResult) -> String {
        if result.is_error() {
            "派发子 agent 失败".into()
        } else {
            "派发子 agent".into()
        }
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let a = match parse_tool_args::<SpawnAgentArgs>(args) {
            Ok(v) => v,
            Err(e) => return ToolResult::error(e),
        };
        let ctrl = &self.control;
        // 名字标签先算好（a.name 随后被移进 spawn 调用）
        let label = a
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(|n| format!("「{n}」"));
        let dispatched = match a.origin {
            SpawnOrigin::Fresh => {
                ctrl.spawn_sub_agent(&ctx.ident.session_id, &a.task, a.tools, a.name)
                    .await
            }
            SpawnOrigin::Copy => {
                ctrl.spawn_copy_agent(&ctx.ident.session_id, &a.task, a.tools, a.name)
                    .await
            }
        };
        match dispatched {
            Ok(id) => {
                let label = label.unwrap_or_else(|| id.clone());
                ToolResult::ok(format!(
                    "Sub agent {label} dispatched: {id} (running). \
                     The result will arrive as a completion message. Use agent_list to check status."
                ))
            }
            Err(e) => ToolResult::error(e),
        }
    }
}

// ─── agent_list ──────────────────────────────────────────────

/// 无参数：列全本会话的子 agent（agent 域的查询面）
#[derive(Deserialize, JsonSchema)]
struct AgentListArgs {}

pub struct AgentList {
    control: std::sync::Arc<dyn AgentControl>,
}

#[async_trait]
impl Tool for AgentList {
    fn name(&self) -> &str {
        "agent_list"
    }

    fn description(&self) -> &str {
        "List this session's sub agents (id, name, status, task summary). Sub agents are \
         conversation partners, not tasks: continue one with send_to_sub_agent, free its \
         slot with release_agent"
    }

    fn input_schema(&self) -> serde_json::Value {
        schema_for::<AgentListArgs>()
    }

    fn prompt(&self) -> &str {
        "List the sub agents of this session with id, name, status (running / idle / \
         hibernated / cancelling) and task summary.\n\
         **When to use**: before steering or releasing a sub agent, or to see what is still \
         running. Background commands are NOT listed here — use task_list for those."
    }

    fn summary(&self, _args: &serde_json::Value, _result: &ToolResult) -> String {
        "列出子 agent".into()
    }

    fn is_concurrency_safe(&self, _: &serde_json::Value) -> bool {
        true
    }

    async fn execute(&self, _args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        match self.control.list_agents(&ctx.ident.session_id).await {
            Ok(agents) if agents.is_empty() => ToolResult::ok("No sub agents."),
            Ok(agents) => {
                let mut out = String::new();
                for a in agents {
                    let handle = if a.name.is_empty() {
                        a.id.clone()
                    } else {
                        format!("{} ({})", a.name, a.id)
                    };
                    let summary = if a.summary.is_empty() {
                        String::new()
                    } else {
                        format!(" — {}", crate::text::truncate_chars(&a.summary, 80))
                    };
                    // 空闲但有后台任务在跑 ≠ 真空闲：这行差别决定要不要休眠/释放它
                    let busy = if a.running_tasks > 0 {
                        format!(" · {} task(s) running", a.running_tasks)
                    } else {
                        String::new()
                    };
                    out.push_str(&format!("[{}] {handle}{summary}{busy}\n", a.status));
                }
                // 池接近上限时提醒释放：名单是模型主动看的，提醒跟着它出现
                if let Ok((used, max)) = self.control.agent_pool_usage(&ctx.ident.session_id).await
                    && max > 0
                    && used * 5 >= max * 4
                {
                    out.push_str(&format!(
                        "\n池 {used}/{max}：接近上限，先 release 掉已完成或不再需要的子 agent 再派新活。\n"
                    ));
                }
                ToolResult::ok(out.trim_end().to_string())
            }
            Err(e) => ToolResult::error(e),
        }
    }
}

// ─── fork_current ────────────────────────────────────────────

#[derive(Deserialize, JsonSchema)]
struct ForkCurrentArgs {}

pub struct ForkCurrent {
    control: std::sync::Arc<dyn AgentControl>,
}

#[async_trait]
impl Tool for ForkCurrent {
    fn name(&self) -> &str {
        "fork_current"
    }

    fn description(&self) -> &str {
        "Fork the current task to a background sub agent (frees the foreground for new input)"
    }

    fn input_schema(&self) -> serde_json::Value {
        schema_for::<ForkCurrentArgs>()
    }

    fn prompt(&self) -> &str {
        "Fork your current work to a background sub agent and free yourself for new input.\n\
         **When to use**: the task at hand is too long, and you want to hand it off so you \
         become available again. The sub agent continues from a snapshot of your current context."
    }

    fn summary(&self, _args: &serde_json::Value, _result: &ToolResult) -> String {
        "fork 当前任务给子 agent".into()
    }

    async fn execute(&self, _args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let ctrl = &self.control;
        match ctrl.fork_current(&ctx.ident.session_id).await {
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
    /// 目标子 agent 的 id 或派发时给的名字
    agent_id: String,
}

pub struct ReleaseAgent {
    control: std::sync::Arc<dyn AgentControl>,
}

#[async_trait]
impl Tool for ReleaseAgent {
    fn name(&self) -> &str {
        "release_agent"
    }

    fn description(&self) -> &str {
        "Permanently delete a sub agent (frees a slot in the agent pool)"
    }

    fn input_schema(&self) -> serde_json::Value {
        schema_for::<ReleaseAgentArgs>()
    }

    fn prompt(&self) -> &str {
        "Permanently delete a sub agent and free its slot in the agent pool (limited to a few slots).\n\
         **When to use**: a sub agent is no longer needed. Prefer this over letting idle agents \
         accumulate — the pool is a scarce resource, release agents you won't reuse."
    }

    fn summary(&self, args: &serde_json::Value, _result: &ToolResult) -> String {
        let id = args.get("agent_id").and_then(|v| v.as_str()).unwrap_or("?");
        format!("释放 agent {id}")
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let a = match parse_tool_args::<ReleaseAgentArgs>(args) {
            Ok(v) => v,
            Err(e) => return ToolResult::error(e),
        };
        let ctrl = &self.control;
        match ctrl
            .release_sub_agent(&ctx.ident.session_id, &a.agent_id)
            .await
        {
            Ok(()) => ToolResult::ok(format!("Sub agent {} released.", a.agent_id)),
            Err(e) => ToolResult::error(e),
        }
    }
}

// ─── send_to_sub_agent（主 → 子）──────────────────────────────

#[derive(Deserialize, JsonSchema)]
struct SendToSubAgentArgs {
    /// 目标子 agent 的 id 或派发时给的名字
    target_id: String,
    /// 消息内容（目标在下一个决策边界读到，不打断当前 Step）
    message: String,
}

pub struct SendToSubAgent {
    control: std::sync::Arc<dyn AgentControl>,
}

#[async_trait]
impl Tool for SendToSubAgent {
    fn name(&self) -> &str {
        "send_to_sub_agent"
    }

    fn description(&self) -> &str {
        "Send a message to an existing sub agent: dispatch new work, steer a running one, or wake \
         a hibernated one. The message is read at the target's next decision boundary"
    }

    fn input_schema(&self) -> serde_json::Value {
        schema_for::<SendToSubAgentArgs>()
    }

    fn prompt(&self) -> &str {
        "Send a message to an existing sub agent in this session.\n\
         **When to use**: continue a finished sub agent, steer a running one, or wake a \
         hibernated one. Use the agent id returned by spawn_agent or a name from agent_list.\n\
         The message does not interrupt the current step; it is read at the next decision boundary.\n\
         If there is no matching sub agent, the call fails and the current tool set is unchanged."
    }

    fn summary(&self, args: &serde_json::Value, _result: &ToolResult) -> String {
        let id = args
            .get("target_id")
            .and_then(|v| v.as_str())
            .unwrap_or("?");
        format!("发消息给子 agent {id}")
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let a = match parse_tool_args::<SendToSubAgentArgs>(args) {
            Ok(v) => v,
            Err(e) => return ToolResult::error(e),
        };
        let ctrl = &self.control;
        match ctrl
            .send_to_sub_agent(&ctx.ident.session_id, &a.target_id, &a.message)
            .await
        {
            Ok(()) => ToolResult::ok(format!(
                "LedgerMessage queued for sub agent {}.",
                a.target_id
            )),
            Err(e) => ToolResult::error(e),
        }
    }
}

// ─── send_to_main（子 → 主）──────────────────────────────────

#[derive(Deserialize, JsonSchema)]
struct SendToMainArgs {
    /// 给主 agent 的完整消息：提问、阶段汇报或结果报告
    message: String,
}

pub struct SendToMain {
    control: std::sync::Arc<dyn AgentControl>,
}

#[async_trait]
impl Tool for SendToMain {
    fn name(&self) -> &str {
        "send_to_main"
    }

    fn description(&self) -> &str {
        "Queue an asynchronous message to the main agent: ask a question, report progress, or \
         send the complete result report. The call does not wait for a reply"
    }

    fn input_schema(&self) -> serde_json::Value {
        schema_for::<SendToMainArgs>()
    }

    fn prompt(&self) -> &str {
        "Send an asynchronous message to the main agent that dispatched you.\n\
         **When to use**: ask when genuinely blocked by ambiguity, a destructive action, or missing \
         credentials, or report interim progress. Do not address the user directly.\n\
         **Result report**: put the complete report in message and call this tool. Wem delivers the \
         text verbatim; a sub agent run cannot finish normally until it has called send_to_main.\n\
         The call only queues the message and does not wait for a reply. If you are waiting on the answer, \
         finish the current turn after sending it; the main agent can wake you later with send_to_sub_agent."
    }

    fn summary(&self, _args: &serde_json::Value, _result: &ToolResult) -> String {
        "报告主 agent".to_string()
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let a = match parse_tool_args::<SendToMainArgs>(args) {
            Ok(v) => v,
            Err(e) => return ToolResult::error(e),
        };
        if a.message.trim().is_empty() {
            return ToolResult::error("message cannot be empty");
        }
        match self
            .control
            .send_to_main(&ctx.ident.session_id, &ctx.ident.agent_id, &a.message)
            .await
        {
            Ok(()) => ToolResult::ok("LedgerMessage queued for main agent.".to_string()),
            Err(e) => ToolResult::error(e),
        }
    }
}

// ─── source_set_enabled（可选来源渐进披露）────────────────────

#[derive(Deserialize, JsonSchema)]
struct SourceSetEnabledArgs {
    /// Source id returned by source_list, for example mcp:github
    source_id: String,
    /// true exposes this optional source in the next step; false removes it
    enabled: bool,
}

pub struct SourceSetEnabled {
    control: std::sync::Arc<dyn AgentControl>,
}

#[async_trait]
impl Tool for SourceSetEnabled {
    fn name(&self) -> &str {
        "source_set_enabled"
    }

    fn description(&self) -> &str {
        "Enable or disable an optional tool source for the current agent"
    }

    fn input_schema(&self) -> serde_json::Value {
        schema_for::<SourceSetEnabledArgs>()
    }

    fn prompt(&self) -> &str {
        "Control the optional source surface after inspecting it with source_list and source_get.\n\
         Core coding sources are always available and cannot be disabled. Enabling an optional \
         source takes effect in the next step; the current tool declaration snapshot stays fixed. \
         The tool schema budget may require disabling another optional source first."
    }

    fn summary(&self, args: &serde_json::Value, _result: &ToolResult) -> String {
        let id = args
            .get("source_id")
            .and_then(|v| v.as_str())
            .unwrap_or("?");
        let enabled = args
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        format!("{}可选来源 {id}", if enabled { "启用" } else { "禁用" })
    }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult {
        let a = match parse_tool_args::<SourceSetEnabledArgs>(args) {
            Ok(v) => v,
            Err(e) => return ToolResult::error(e),
        };
        match self
            .control
            .set_source_enabled(
                &ctx.ident.session_id,
                &ctx.ident.agent_id,
                &a.source_id,
                a.enabled,
            )
            .await
        {
            Ok(()) => ToolResult::ok(format!(
                "Source {} will be {} in the next step; the current step is unchanged.",
                a.source_id,
                if a.enabled { "enabled" } else { "disabled" }
            )),
            Err(e) => ToolResult::error(e),
        }
    }
}

// ─── 注册 ────────────────────────────────────────────────────

/// 会话域的 agent 工具注册（SessionRegistry 装配尾部调用；control 在构造
/// 时捕获，不经 ToolContext——工具系统对子 agent 的知识为零）
pub fn register_agent_tools(
    reg: &crate::agent::tools::ToolRegistry,
    control: std::sync::Arc<dyn AgentControl>,
) {
    reg.register_runtime(std::sync::Arc::new(SpawnAgent {
        control: control.clone(),
    }));
    reg.register_runtime(std::sync::Arc::new(AgentList {
        control: control.clone(),
    }));
    reg.register_runtime(std::sync::Arc::new(ReleaseAgent {
        control: control.clone(),
    }));
    reg.register_runtime(std::sync::Arc::new(ForkCurrent {
        control: control.clone(),
    }));
    reg.register_runtime(std::sync::Arc::new(SendToSubAgent {
        control: control.clone(),
    }));
    reg.register_runtime(std::sync::Arc::new(SendToMain {
        control: control.clone(),
    }));
    reg.register_runtime(std::sync::Arc::new(SourceSetEnabled {
        control: control.clone(),
    }));
}
