# 接口

> 状态：定稿（2026-10-02）。
> 讲 crate 之间怎么对接：谁依赖谁、每个 crate 对外暴露什么、几个关键 trait / 公开入口的形状。**只列接口，不展开实现**（实现见各模块源码）。
> 读者假定懂 Rust。上位背景见同目录 [README.md](README.md)。

## 依赖方向

```
wem-tui ─┐
wem-web ─┼─（只依赖 protocol，经 WS 通信）─→ wem-protocol
wem-vscode ┘

wem-daemon ─→ wem-core ─→ wem-protocol
```

- 客户端 crate **不依赖 wem-core**——它们只依赖 `wem-protocol`，通过 WS 与 daemon 对话。这是「协议独立」的解耦点：改内核不影响客户端编译。
- `wem-daemon` 依赖 `wem-core`（薄壳，不含业务逻辑）。
- `wem-core` 依赖 `wem-protocol`。
- 全部 crate 入口带 `#![warn(unreachable_pub)]`——pub 面最小化靠编译器盯。

## wem-protocol：跨端契约

纯数据类型，零执行逻辑。客户端与内核共享这些名字：

| 类别 | 关键类型 |
|---|---|
| 消息 | `Message`、`ContentBlock`、`Role` |
| 事件 | `AgentEvent`、`AgentEventNotification`、`Phase`、`AgentState` |
| RPC | `rpc::methods::*`（方法名常量，唯一来源）、`rpc::notifications::*` |
| 编解码 | `jsonrpc::{Frame, Request, Response, Notification, parse_frame}`、错误码常量、`PROTOCOL_VERSION` |
| 会话 | `AgentConfig`、`CreateSessionRequest`、`SessionSummary`、`SessionRoster`、`RosterEntry`、`DeliveryMode`、`MessageSource` |
| 配置 | `Config`、`ProviderInfo`、`McpServerConfig`、`ServerConfig`、`DatabaseConfig` |
| 权限 | `PermissionRule`、`ApprovalDecision`、`Decision`、`DecisionReason`、`RuleUpdate` |
| 知识 | `Block`、`Document`、`BlockType`、`MoveTarget` |
| provider | `ProviderInfo`、`ModelInfo`、`WireApi` |
| 上下文 | `ContextPolicy`、默认窗口常量 |
| 环境注入 | `injection::{ContextFragment, SimpleFragment}` |
| 其他 | `paths`（数据 / 配置 / 日志路径）、`project`（项目锚定）、`hooks`、`stats`、`commands`、`audio` |

新增跨端类型放这里；只在一个端用的类型不放。

## wem-core：内核对外面

`wem-core/src/lib.rs` 暴露的模块：`agent`、`audio`、`knowledge`、`config`、`error`、`repo`、`util`。

### 会话与管理器

- `agent::SessionManager`——会话表 + 装配点，daemon 与测试的唯一入口。构造用 `SessionManager::with_db(...)`（生产）或 `new()`（无 DB 测试）。
  - 生命周期：`create_session` / `load_session`（惰性装载）/ `get_session` / `destroy_session` / `list_session_summaries` / `list_projects`
  - 会话操作（转发到 `Session`）：`start_chat_stream`（起一轮）、`abort_session`、`resolve_permission`、`resolve_question`、`send_to_agent`、`terminate_task`、`read_task_output`、`clear_conversation`、`dequeue_input`、`force_compact`、`rewind_to_snapshot`、`set_session_model` / `set_session_thinking`、`session_snapshot`、`session_roster`、`search_history`、`list_files`
  - 事件订阅：`subscribe_all_events`（`(session_id, agent_id, AgentEvent)`）、`subscribe_roster_changes`、`subscribe_session_events`
  - 全局：`reload_config`（热重载）、`list_models`、`stats`、`agent_log`
- `agent::AgentRuntime`——单个 agent 的执行体；`AgentRuntime::run(runtime, session_id, input, on_done)` 起一轮循环。

### ExecContext：装配依赖包

`SessionManager` 把外部资源一次性打进 `ExecContext`，注入每个 `Session`（依赖显式传递，无容器）：
`db`（可选 SQLite）· `registry`（模型注册表）· `tools`（工具注册表）· `hooks`（hook 引擎）· `stats` · `global_policy`（上下文策略）· `max_sub_agents` · `idle_timeout_secs` · `all_events_tx`（全局事件汇聚）· `control`（`AgentControl` 回调面）。

### Tool trait（工具契约）

`agent::tools::Tool`（`interface.rs`）。每个工具实现：

```rust
fn name(&self) -> &str;
fn description(&self) -> &str;                        // 给模型的一句话
fn input_schema(&self) -> serde_json::Value;          // 参数 schema（schemars 生成）
fn prompt(&self) -> &str { "" }                       // 给模型的详细用法（进工具指南）
async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolResult;
// 声明面（默认值可覆写）：
fn is_concurrency_safe(&self, args) -> bool { false } // 能否并发进同一批
fn max_result_chars(&self) -> usize { 40_000 }
fn validate_input(&self, args) -> Result<(), String> { Ok(()) }
fn summary(&self, args, result) -> String;            // 界面摘要
fn path_targets(&self, args, working_dir) -> Vec<PathBuf>;   // 文件守卫用
fn command_target(&self, args) -> Option<String>;            // 危险命令判定用
```

工具在 `ToolRegistry` 注册；会话建立时按角色（主 / 子）裁剪出本会话可用集（`tool_surface::effective_tools`）。

### AgentControl（工具回调面 → 会话）

`agent::sessions::agent_tools::AgentControl`——工具域只认这个 trait，不依赖会话具体类型（依赖倒置）：

```rust
async fn spawn_sub_agent(&self, session_id, task, tools, name) -> Result<String, String>;
async fn release_sub_agent(&self, session_id, agent_id) -> Result<(), String>;
async fn fork_current(&self, session_id) -> Result<String, String>;
async fn send_message(&self, session_id, from_id, target_id, message) -> Result<(), String>;
```

实现体是 `SessionControl`（按 session_id 路由到 `Session`）。

### 知识库契约

`knowledge::storage::types`：`DocumentStore`（文档 CRUD）与 `BlockStore`（块 CRUD / 定位 / 整文档替换）。实现是 `storage::sqlite::SqliteStore`；`storage::loro_backend` 是可选同步后端（feature = "loro"）。

### 模型接入

`agent::provider::ModelRegistry`：`from_providers(...)` / `build_from_config(...)` 构造；`resolve(model)` 取条目、`resolve_route(model)` 取 `(wire, Arc<dyn Provider>)`、`context_window(model)` 取窗口、`list_models()` / `default_model()`。`Provider` trait 由三家客户端实现（Chat / Responses / Anthropic）。

### 事件与持久化

- 会话事件枚举 `agent::sessions::events::SessionEvent`（`Meta` / `LoopStart` / `LoopEnd` / `Message` / `CompactBoundary` / `Cleared` / `TaskForked` / `TaskSettled` / `InputQueued` / `InputClaimed`）。这是事件流的载荷类型，落 `session_events` 表。
- `agent::runtime::loop_runner::{PersistFn, DoneCallback}`——循环落盘与收尾的回调形状，由 `ExecContext` 注入。

## wem-daemon：服务形态对外面

`wem-daemon/src/lib.rs` 暴露：`daemon_main`、`init`、`server`、`ws`、`config_file`、`config_watcher`、`settings`、`logging`，以及 `DaemonState`。

- `daemon_main::run_daemon(host, port)`——`wem daemon` 子命令入口（日志 → init → run_server）。
- `init`——初始化序列，组件构建的单一入口。
- `server::run_server(addr, ctx)`——axum 应用（`GET /api/v1/health` + `/ws`）+ 退休监控。
- `ws::handler`——连接生命周期 + 握手（回环绑定 + Origin 校验）+ method 总路由；各命名空间分派到 `ws::agent_rpc`（sessions / session / agent / projects）、`ws::knowledge_rpc`（documents / blocks）、`ws::audio_rpc`（audio / config）。
- `config_file` / `config_watcher`——wem.json 的读 / 原子写 / 监视热重载。

daemon **不含业务逻辑**：RPC handler 只做参数解码 → 调 `SessionManager` / `SqliteStore` → 投影成响应。

## 客户端与后端的接口（DaemonApi）

`wem-tui`（以及测试替身）通过一个 trait 访问后端（`wem-tui/src/daemon_api.rs`），使 App 依赖抽象而非具体连接：

```rust
trait DaemonApi {
    fn connected(&self) -> bool;
    fn set_focus(&self, session_id: &str);
    async fn create_session(&self, opts) -> Result<String, String>;
    async fn start_chat(&self, session_id, message, request_id, attachments)
        -> Result<broadcast::Receiver<AgentEvent>, String>;
    async fn send_to_agent(&self, session_id, agent_id, message) -> Result<(), String>;
    // 审批 / 提问回执、模型、任务、知识库、设置…（每个方法对应一个 RPC method）
}
```

两个实现：`ws_client::AgentClient`（真连 daemon）与 `memory_daemon::MemoryDaemon`（测试用，直连内核，不连网）。

事件推送到客户端走 `AgentEventNotification`（WS notification `agent.event`），客户端按自己当前看的 session 过滤。

## 边界一览（谁不该碰谁）

- 客户端**不依赖 core**——只用 protocol + WS。
- daemon **不含业务逻辑**——`ws/` 里出现会话/工具/循环的实现就是越界。
- tool 域**不认会话具体类型**——只认 `AgentControl`。
- provider 客户端**各写各的**——协议差异在各自实现里，公共形状在 protocol 的 `Message` / `ContentBlock`。
- 加跨端类型 → protocol；改内核行为 → core；加 RPC method → `rpc.rs` 常量 + daemon 的 match arm + 客户端 `DaemonApi`。
