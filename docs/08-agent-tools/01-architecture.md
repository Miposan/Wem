# Agent 工具系统

## 一、从一次调用开始

用户说：“修掉这个编译错误，确认测试能过。”

AI 先读源码、搜索配置，再修改文件，然后运行测试。测试超过等待期后转为后台任务；如果需要查外部 issue，它会使用 MCP 工具；如果长对话里某条旧约束已经离开当前上下文，它会检索自己的持久对话记录；如果需要并行调研，它可以派一个子 Agent。

这些动作最终都会变成模型发出的工具调用：

```json
{
  "name": "read_file",
  "arguments": "{\"path\":\"src/main.rs\"}"
}
```

模型只输出名称和参数。工具系统回答四个问题：

```text
当前 Agent 能看到什么动作
参数是否有效、是否允许执行
动作由谁执行、结果怎么返回
调用后是否留下需要管理的任务或对象
```

对应的四个概念是：

```text
ToolAppId      App 的标识（builtin: / mcp: / plugin:）
operation      模型可调用的动作
AgentToolSet   当前 Step 的动作快照
TaskRegistry   长期任务与复杂对象控制面
```

```mermaid
flowchart TB
    model["模型"] -->|"operation"| toolset["AgentToolSet"]
    registry["AppRegistry<br/>App + operation"] --> toolset
    toolset --> executor["统一执行链"]
    executor --> result["ToolResult"]
    executor --> tasks["TaskRegistry"]
    registry --> appview["AppView<br/>app_list / app_get"]
    appview --> model
```

## 二、App 与 operation

App 是能力包，operation 是具体动作。

```text
builtin:filesystem
  read_file
  write_file
  apply_patch

builtin:shell
  shell_exec

builtin:tasks
  task_list
  task_output
  task_terminate

builtin:history
  history_search

mcp:github
  mcp__github__create_issue
  mcp__github__list_pull_requests
```

模型调用 operation，不调用“文件系统 App”或“Shell App”这样的抽象整体。App 负责目录、归组、状态和来源；operation 保留精确参数契约。

`ToolAppId` 使用三种前缀，且只标识真正的 App：

```text
builtin:<name>
mcp:<server>
plugin:<id>
```

会话运行时注入的协议操作会进入模型工具面，但它们没有 `ToolAppId`，因此不会出现在 App 目录里。

## 三、App 查询控制面

Agent 可以先用两个只读工具了解能力面：

```text
app_list    列出 App、标题、静态状态、运行态和披露状态
app_get     查询一个 App 的 detail 与 operation 目录
```

它们属于 `builtin:app-control`。

两个工具都把 `AppRegistry::app_view` 产出的 `ToolAppView` 渲染成文本。状态行是三段拼接：静态状态、运行态、披露状态。

```text
<app_id> — <title> [<status>; <运行态>; <披露状态>]
<overview>
```

- 静态状态是 `ToolAppStatus`，只有 `Ready` 和 `NeedsConfig`；`builtin:web` 缺 `web_search` 时补一行占位 operation，状态算 `NeedsConfig`。
- 运行态来自 `AppHost` 的 `AppState`，取 `running`、`stopped`、`failed`；进程内 App 在首次 operation 调用时进入 `running`。
- 披露状态由 `app_ops::disclosure_status` 算出：`direct`（核心 App，直接进入工具面）、`enabled`、`deferred`（已启用但超出 schema 预算）、`opt-in`（未启用的可选 App）。

`builtin:web` 在 `web_search` 未配置时，`app_get` 的输出是这样：

```text
builtin:web — Web [NeedsConfig; stopped; opt-in]
1 installed operations
Detail: web_search requires Tavily configuration
Operations:
- web_fetch [available] — Fetch a URL and return markdown
- web_search [unavailable] — Search the web
  Reason: web_search requires Tavily configuration
```

MCP server 只有成功安装 operation 后才会出现在目录里；连接断开后的状态展示属于后续 MCP 生命周期工作。

查询目录不等于授权。`app_get` 列出的 operation 仍要进入当前 `AgentToolSet`，通过参数校验和权限引擎，才能执行。

## 四、AppRegistry 与 AgentToolSet

`AppRegistry` 是进程级工具池。每个条目包含：

```text
ToolAppId          所属 App；运行时协议操作为 None
ToolHandler        Plain / Fs / Shell 执行形态
ToolOrigin         安装来源
provider_verdict   外部工具附带的静态风险结论
ToolSpec           operation 规格
```

文件工具实现 `FsTool`，交出路径事实；命令工具实现 `ShellTool`，交出命令事实；普通工具走 `Plain`。同一个工具对象只保存一份。

安装来源由 `ToolOrigin` 表示：

```rust
pub enum ToolOrigin {
    BuiltIn,
    Runtime,
    Mcp { server: String },
    Plugin { id: String },
}
```

Agent 不直接面对整个工具池。每个 Step 用这些输入解析动作面：

```text
AppRegistry
AgentConfig.allowed_tools
AgentConfig.enabled_apps
ToolRole
tool_schema_budget
→ AgentToolSet
```

解析入口是 `AgentToolSet::resolve`（`agent/tools/tool_surface.rs`）。`allowed_tools` 只对子 Agent 起裁剪作用：父级给它哪几样，它就只该有哪几样。主 Agent 一律跟着注册表走，内核新增、删除、改名工具，下一步自动生效。这条规则的原因是老会话的 `allowed_tools` 是创建时物化的「当时的全部工具」，主 Agent 若也按它裁剪，后加的内置工具（history_search / timer / app_list 等）在这些会话里永远不可见。`ToolRole` 区分主 Agent 和子 Agent。`spawn_agent / fork_current / release_agent / send_to_sub_agent / send_to_main` 是会话运行时注入的协议操作：它们必须以工具调用形式发给模型，但不是工具 App，也不出现在 `app_list / app_get` 中。

工具面分两层。文件、搜索、Shell、历史检索、任务、App 查询、用户交互和系统时间属于核心 coding App，直接进入 `AgentToolSet`。Web、MCP 和其他非核心 App 属于可选 App：`app_list / app_get` 总是展示当前角色可发现的目录，但未启用时不展开 operation schema；模型调用 `app_set_enabled` 后，配置写入 `agents.config`，下一个 Step 才进入声明面。可选 App 只有被**点名**才进候选：`enabled_apps` 里点了这个 App，或 `allowed_tools` 里点了它的某个 operation。不是「白名单非空就把所有可选 App 拉进来」。

`builtin:shell` 始终是一个 App，PowerShell、pwsh、cmd、sh 和 bash 是它内部的可替换 backend，不拆成多个 App。`app_get` 显示当前 backend；模型通过同一个 `shell_exec` operation 使用它。

`tool_schema_budget` 默认 16,384 token。核心工具不受它影响；可选 App 按 App 为单位进入声明面，超过预算的标记为 deferred，`app_list / app_get` 仍能看见它。`app_set_enabled` 启用一个会超预算的 App 时会失败，需要先禁用其他可选 App。值为 0 表示不限制可选 schema。

```text
主 Agent 不能看到 send_to_main
子 Agent 不能看到 spawn_agent / agent_list / fork_current / release_agent
子 Agent 不能看到 send_to_sub_agent / ask_user
```

两张排除表是 `tool_surface.rs` 里的 `MAIN_AGENT_EXCLUDED_TOOLS` 和 `SUB_AGENT_EXCLUDED_TOOLS`。白名单能裁掉工具能力，裁不掉 `PROTOCOL_TOOLS` 里的回传通道：子 Agent 拿不到 `send_to_main`，任务跑完也交不回结果。

`AgentToolSet` 是 Step 快照。模型声明、系统提示里的工具说明和执行时成员判断使用同一份集合。工具池变化只影响后续 Step。

## 五、ToolSpec

每个 operation 注册时生成一份 `ToolSpec`：

```rust
pub struct ToolSpec {
    pub name: String,
    pub overview: String,
    pub description: String,
    pub input_schema: serde_json::Value,
    pub usage: String,
}
```

字段分工：

| 字段         | 用途                      |
| ------------ | ------------------------- |
| name         | 调用键、权限匹配键        |
| overview     | App 目录中的一句话说明    |
| description  | 模型 API 请求里的用途说明 |
| input_schema | 参数结构                  |
| usage        | 系统提示中的使用指南      |

发给模型的 `ToolDef` 是窄投影：

```text
name
description
input_schema
```

`ToolSpec::from_parts` 把 `description` 的第一句（到换行、`.` 或 `。` 为止）填进 `overview`，所以目录里的一句话说明和模型看到的描述不会各写一份。`Tool::summary(args, result)` 是一次调用后的动态界面摘要。

工具实现 `Tool` trait：

```rust
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn input_schema(&self) -> serde_json::Value;
    fn prompt(&self) -> &str { "" }
    fn spec(&self) -> ToolSpec;
    fn summary(&self, args: &serde_json::Value, result: &ToolResult) -> String;
    fn is_concurrency_safe(&self, args: &serde_json::Value) -> bool { false }
    fn result_spill_limit_chars(&self) -> Option<usize> { Some(50_000) }
    fn validate_input(&self, args: &serde_json::Value) -> Result<(), String> { Ok(()) }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult;
}
```

默认策略保守：默认不并发，文字结果超过五万字符时完整落盘，参数没有额外语义校验。`read_file` 返回 `None`，表示读取 artifact 的结果不再落盘，避免“读落盘文件又生成新落盘文件”的循环。

## 六、执行链

一次调用按固定顺序执行：

```mermaid
sequenceDiagram
    participant M as 模型
    participant L as AgentLoop
    participant S as AgentToolSet
    participant P as PermissionEngine
    participant T as Tool
    participant R as TaskRegistry

    M->>L: tool_call
    L->>S: 查找 operation
    L->>L: parse + validate
    L->>P: ToolFacts
    P-->>L: Allow / Ask / Deny
    L->>T: execute
    T-->>L: ToolResult
    T->>R: register or update task
    L-->>M: tool_result / task handle
```

执行链负责：

```text
成员判断
schema 与语义校验
路径和命令事实收集
权限判定与审批
Hook
并发调度
结果截断与大输出落盘
长任务登记
```

Shell 的模型面适配层只解析一种调用形态：跑一条新命令。解释器启动、权限事实和前台、后台命令编排在 `agent::shell` 域内完成。待执行的命令作为命令事实交给权限引擎，危险命令在启动前完成判定。

工具结果超过自身上限时会保存到会话数据目录，正文只留最多 2,000 字符的预览，并把 `ToolArtifactRef` 留在 `ToolResult` 内容块里。预览优先在窗口后半段的最后一个换行处结束，避免模型看到半行。完整结果不再依赖预览字符串尾部的「文件在哪」提示；后续上下文裁剪只处理正文，路径和原始大小仍然是结构化事实。

落盘发生在 `PostToolUse` 之后，hook 追加的检查输出也属于完整结果。artifact 保留到 Session 销毁，不在热路径上按数量淘汰，避免旧历史还引用路径时文件已经被删。

落盘失败时保留完整正文并放弃 artifact；工具调用本身仍然成功，由后续上下文预算和历史检索继续兜底。

```mermaid
flowchart TB
    output["工具原始输出"] --> exempt{"工具允许落盘？"}
    exempt -- "否" --> batch
    exempt -- "是" --> single{"超过 50,000 字符？"}
    single -- "是" --> artifact["完整正文落盘<br/>生成 ToolArtifactRef"]
    artifact --> preview["正文缩为最多 2,000 字符预览"]
    preview --> batch{"同批可落盘结果总量<br/>超过 200,000 字符？"}
    single -- "否" --> batch
    batch -- "超出当前剩余额度" --> spill["完整正文落盘<br/>或缩短已有预览"]
    batch -- "未超出 / 工具豁免" --> context
    spill --> context["Composer 按模型窗口<br/>继续公平收紧正文"]
    context --> request["模型请求<br/>正文预览 + artifact 路径"]
```

同一条结果可能先经过单工具上限，再经过整批结果预算。第二次收缩只缩短预览，不会覆盖指向原始正文的 `ToolArtifactRef`。批级预算会把剩余额度算进预览大小；某个结果落盘后，后续短结果仍可继续使用剩余预算。

最后一道是模型上下文预算：小窗口使用更小的工具结果上限。此时只改模型可见副本，已有 artifact 路径继续保留；没有 artifact 的完整结果仍在 `AgentMessageLog` 中，可以用 `history_search` 找回。

并发安全调用可以进入并发批，上限 8；非并发安全调用串行。结果最后按模型原始顺序返回。

## 七、TaskRegistry

调用结束后可能留下：

```text
后台命令
子 Agent
未来 App 复杂对象
```

这些对象的内部实现不同，但外部管理问题相同：

```text
属于谁
什么状态
输出在哪里
怎么停止
结束后怎么通知
```

每个 Session 拥有自己的 `TaskRegistry`；它保存本会话的外部控制面：

```text
id
agent_id
kind          所属域 + 对象 kind
name / summary
status
output
stop
started_at / updated_at
```

`TaskKind` 是开放标识：归属域（`TaskDomain`）只有 `Shell` 和 `App(ToolAppId)` 两种，形态名单独存一个字符串，加一种对象不用改枚举。当前只有一种形态：

```text
shell / background-command
builtin:indexer / build    未来 App 对象的样例形态
```

状态只有四个：

```text
Running
Done { exit }
Failed(TaskFailureReason)
Cancelled
```

`TaskFailureReason` 是结构化原因，分四种：命令启动或等待失败（`CommandFailed`）、子 Agent 执行失败（`SubAgentFailed`）、输出持久化失败（`OutputPersistenceFailed`）、旧 daemon 退休后恢复的登记（`DaemonInterrupted`）。非零退出仍由 `Done { exit }` 表示；失败类别不靠解析错误文本判断。

后台命令的完整输出持续写 `bg-<id>.txt`。stdout/stderr 由任务自己的异步输出状态串行追加，文件句柄是 `tokio::fs::File`；等待写盘时通过异步锁对管道施加背压，不占用 tokio worker。内存侧每个流只保留最后 2 MiB 和丢弃字节数，长构建不会按时间序、stdout、stderr 各保存一份无界全文。输出目录或文件写失败会把任务落定为 `Failed(OutputPersistenceFailed)`，不会一边丢失落盘结果一边报告 `Done`。

落定使用 CAS：`TaskRegistry::settle` 只对 `Running` 行生效，迟到的退出或取消回调覆盖不了先到的终态。

登记行不带进度投影：真正需要「进度」的实体（例如后台命令的增量输出）经各自的输出源表达，不为「以后可能有的 App 对象」预付进度通道。终态由 `TaskGuard::finish` 落定并通知所属 Agent。

创建者声明输出和停止入口：

```rust
pub trait TaskOutputSource: Send + Sync {
    async fn read(&self, offset: Option<usize>) -> Option<String>;

    /// 最后一次产出时刻：区分「刚启动还没输出」与「已经静默十分钟」
    async fn last_output_at(&self) -> Option<std::time::SystemTime> { None }
}

pub trait TaskStop: Send + Sync {
    async fn stop(&self) -> bool;
}
```

`task_list` 只列当前仍有生命周期的对象，可按 App 过滤；终态登记行仍保留在表里，`task_output` 用完成消息里的 id 继续读取结果，只有 `TaskRegistry::prune` 超过保留条数时才淘汰最旧的终态行。`task_output` 和 `task_terminate` 统一调用登记行入口，不理解对象内部实现。

`task_output` 一次可以读 1 到 5 个 id，单个任务失败只影响自己那一段。运行中的任务同一 id 有 10 秒节流，重复查会直接被拒。每次返回都带状态头（kind、状态、已运行时长、最后输出在多久之前），没有新输出时说清「已运行多久、最后一次写出在多久之前」，模型据此判断是刚启动、在编译还是卡住了。

**子 Agent 不在 task 域。** `task_list` / `task_output` / `task_terminate` 只服务 shell 域（后台命令）。子 Agent 是对话伙伴，生命周期与控制面都不同：发现靠 `spawn_agent` 返回的 id，续聊用 `send_to_sub_agent`，释放槽位用 `release_agent`；它的结果由 `send_to_main` 交回，不走输出流。UI 的执行单元条仍然统一展示两类对象，那是呈现层，不是控制面。

## 八、App 私有状态

未来复杂 App 的内部可能维护索引图、浏览器会话、构建依赖图等私有状态。这类状态由 App 自己存储与管理，`TaskRegistry` 不保存指向它的引用。等第一个真实复杂 App 出现、恢复需求明确之后，再按其需要设计持久化。后台命令继续写 `background_tasks`，子 Agent 继续写 `agents`。

## 九、来源安装

外部来源通过 `ToolProvider` 安装：

```rust
pub trait ToolProvider: Send + Sync {
    fn info(&self) -> ToolProviderInfo;
    fn install(&self, registry: &AppRegistry) -> Result<(), String>;
}
```

Provider 只安装声明；校验、权限、执行、Hook、结果处理和任务登记都走统一执行链。它拿的是共享引用，靠 `AppRegistry` 内部的锁换掉一个来源的条目，不重建整张表。

同一来源按组替换：

```text
校验新集合
移除旧集合
写入新集合
递增 generation
```

当前 Step 继续使用快照，下一个 Step 消化变化。

卸载定义不自动销毁已创建的对象。来源卸载时要说明是否停止运行中任务、保留输出、释放进程或子 Agent，以及历史审计如何标记来源。

## 十、实施状态

已实施：

```text
App 归组
ToolSpec
AppView
app_list / app_get
AgentToolSet 快照
统一执行链
开放 TaskKind
task_list 按 App 过滤
MCP 启动安装与 tools/list_changed 动态刷新
generation 与来源原子替换
历史记录检索
渐进披露
```

尚未实施：

```text
allowed_apps 策略
真实复杂 App Producer
复杂对象持久化与恢复协议
来源卸载资源清理
```

## 附录：内置 App

| App                   | operation                                                                                                             |
| --------------------- | --------------------------------------------------------------------------------------------------------------------- |
| builtin:filesystem    | `read_file`、`write_file`、`apply_patch`                                                                        |
| builtin:search        | `glob`、`grep`                                                                                                    |
| builtin:shell         | `shell_exec`                                                                                                        |
| builtin:history       | `history_search`                                                                                                    |
| builtin:system        | `current_time`、`timer`                                                                                             |
| builtin:interaction   | `ask_user`                                                                                                          |
| builtin:app-control   | `app_list`、`app_get`                                                                                             |
| builtin:tasks         | `task_list`、`task_output`、`task_terminate`                                                                    |
| builtin:web           | `web_fetch`、`web_search`（可选 App）                                                                             |
| `mcp:<server>`       | 该 server 安装的 MCP 工具（可选 App）                                                                                |

`web_search` 需要 Tavily 配置。知识库不注册 agent 工具：文档编辑由前端编辑器经 ws knowledge RPC 直连 daemon 存储完成，不经模型。

`history_search` 只查询当前执行 Agent 的追加历史。模型提交查询词、结果数和邻域条数；工具从 `ToolContext` 取得当前 `session_id` 和 `agent_id`，通过 `HistoryQuerySource` 取得对应 `AgentMessageLog` 的检索结果。主 Agent 的运行身份是 `main`，查询源会把它映射成存储键 `main-{session_id}`；子 Agent 直接使用自己的 `agent_id`。因此主 Agent 与子 Agent 不会互相读取历史。

子 Agent 控制动作由会话运行时注入：主 Agent 可用 `spawn_agent`、`agent_list`、`fork_current`、`send_to_sub_agent`、`release_agent`；子 Agent 可用 `send_to_main`；两者都可用 `app_set_enabled`。它们是运行时协议操作，不是内置 App，注册来源是 `ToolOrigin::Runtime`。
