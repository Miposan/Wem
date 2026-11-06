# Agent 工具系统

## 一、AI 会调用什么工具

从一个常见任务开始：用户说“修掉这个编译错误，并确认测试能过”。AI 会先读源码和配置，定位错误后修改文件，再运行测试。如果测试要跑很久，它可以把命令放到后台，先继续检查别的代码；如果需要反复输入命令，它可以复用一个终端进程；如果还要查外部 issue 或派一个子 Agent 调研，就会用到外部工具和子 Agent。

这些动作最终都变成模型发出的工具调用：

```json
{
  "name": "file_read",
  "arguments": "{\"path\":\"src/main.rs\"}"
}
```

模型只能发出名称和参数。工具系统负责确认这个 Agent 能不能用这个工具、参数是否有效、这次调用是否允许执行，然后执行操作，把结果交回模型，或者在调用结束后继续管理后台任务和持久进程。

### 1. 短一次性工具

短一次性工具在一次调用内完成，直接返回结果，不留下执行状态。

```text
file_read     读一个文件
grep          搜索代码
glob          找文件
current_time  取当前时间
web_fetch     抓取一个网页
```

“短”指调用完成后没有需要管理的对象，不完全等于墙钟时间。一次网络请求可能等几秒，但只要返回后没有残留状态，它仍属于短一次性工具。

### 2. 长一次性工具

长一次性工具启动或等待一个有终点的任务。任务可以同步等完，也可以转到后台，之后通过任务句柄读取输出或停止它。

```text
前台 shell_exec       最多等待 timeout_secs，默认 5 秒
后台 shell_exec       返回任务句柄，稍后读取输出
一次性子 Agent 任务   派出后后台执行，完成时通知主 Agent
```

前台命令超过等待期后不终止、不重启，而是把同一个任务转成后台句柄；显式 `run_in_background` 则从启动时就不等待。两者共用任务登记表，有独立状态、输出和停止入口。到达完成、失败或取消后，任务不再接受新的工作。

### 3. 持久动态工具

持久动态工具在第一次调用后留下一个可继续操作的对象或执行体。模型拿到句柄，后续调用可以继续读、写、控制或唤醒它。

```text
持久进程    shell_exec 返回 process_id，后续继续写入 stdin、读取新输出
子 Agent    spawn_agent 创建后可以待机、再派活、休眠和唤醒
未来扩展    浏览器会话、数据库会话、远程开发环境
```

这里的“动态”指工具创建出来的实例。持久进程的工具定义仍是 `shell_exec`，真正持久的是 `ExecManager` 里的进程对象；子 Agent 的调用入口是 `spawn_agent`，真正持久的是会话成员表里的 Agent。

### 4. 动态接入的工具定义

工具定义也可以在运行期接入。内置 Rust 工具随 daemon 启动注册；MCP server 提供的工具按来源安装；未来插件也会走同一入口。

```text
内置工具    ToolRegistry::new() 注册
MCP 工具    McpToolProvider 安装
插件工具    未来 ToolProvider 安装
```

定义来源和调用形态是两个维度。一个 MCP 工具可以是短一次性调用，也可以启动后台任务，还可以创建持久资源。因此不能把“MCP 工具”和“后台命令”放在同一个分类轴里。

```mermaid
flowchart LR
    request["修复编译错误"] --> investigation["读源码 / 搜索"]
    request --> edit["修改文件"]
    request --> validation["运行测试"]
    investigation --> short["短一次性工具"]
    edit --> short
    validation --> long["长一次性工具"]
    validation --> persistent["持久动态工具"]
    request --> subagent["子 Agent"]
    subagent --> persistent
    request --> external["MCP / 插件工具"]
    external --> definition["动态接入的工具定义"]
```

## 二、框架设计：工具池与 Agent 可用工具

工具系统分四层：来源安装定义，工具池保存定义，每个 Agent 在每个 Step 解析出可用工具，执行链统一调用并管理调用后的任务。

```mermaid
flowchart LR
    provider["ToolProvider<br/>安装工具定义"] --> registry["ToolRegistry<br/>进程工具池"]
    registry --> resolve["AgentToolSet::resolve"]
    policy["allowed_tools<br/>筛选策略"] --> resolve
    role["ToolRole<br/>Main / SubAgent"] --> resolve
    resolve --> toolset["AgentToolSet<br/>本 Step 可用工具"]
    toolset --> declaration["ToolDef + 工具说明"]
    toolset --> executor["execute_tools<br/>统一执行链"]
    executor --> permission["PermissionEngine"]
    executor --> result["ToolResult"]
    executor --> tasks["TaskRegistry<br/>任务与资源"]
```

### 1. 工具池：ToolRegistry

`ToolRegistry` 用于保存当前安装的全部工具定义和实现，回答的是：“这个进程里现在有哪些工具可以进入候选范围？”每个条目包含：

```text
ToolHandler   Plain / Fs / Shell 三种执行形态
ToolSource    BuiltIn 或 Provider；Provider 才携带外部风险提示
ToolDef       模型可见声明
```

普通工具对应 `ToolHandler::Plain`，没有路径和命令事实。文件工具对应 `ToolHandler::Fs`，注册入口要求它实现 `FsTool`。命令工具对应 `ToolHandler::Shell`，注册入口要求它实现 `ShellTool`。

### 2. Agent 可用工具：AgentToolSet

Agent 不直接面对整个工具池。每个 Step 组装上下文时，系统用三样输入解析出当前 Agent 的工具集：

```text
ToolRegistry
+ AgentConfig.allowed_tools
+ ToolRole
→ AgentToolSet
```

`AgentConfig.allowed_tools` 是筛选策略。空列表表示使用全部候选工具；非空列表表示只保留列出的工具。策略会持久化，不会在会话创建时展开成完整名单。这样，之后新安装且符合策略的工具可以在后续 Step 进入集合。

`AgentToolSet` 是 Step 快照。模型看到的工具声明、系统提示里的工具说明、执行时的成员判断，都使用同一份集合。工具池在模型调用和工具执行之间发生变化时，当前 Step 不受影响，后续 Step 会重新解析。

例如工具池里有 `file_read`、`shell_exec`、`ask_user`。主 Agent 派生子 Agent 时只申请 `shell_exec` 和 `ask_user`；子 Agent 的角色规则会排除 `ask_user`，所以该 Step 的 `AgentToolSet` 只剩 `shell_exec`。工具池里的其他工具仍然存在，只是没有进入这个子 Agent 的行动范围。

### 3. 子 Agent 的角色规则

子 Agent 不能获得：

```text
spawn_agent
fork_current
ask_user
```

前两个工具会继续派发新 Agent，容易形成失控树；`ask_user` 的挂起槽属于主 Agent，子 Agent 需要用户输入时通过 `send_to_agent` 交回主 Agent。

主 Agent 派生子 Agent 时，显式工具列表只能缩窄主 Agent 的已有范围；没有交集时拒绝创建，避免子 Agent 获得主 Agent 没有的能力。

### 4. 调用时的权限边界

`AgentToolSet` 回答“这个 Agent 能看到和执行哪些工具”。

```text
工具是否在当前 AgentToolSet 中
→ 参数是否有效
→ 文件路径 / 命令 / 静态结论是否触发规则
→ Allow / Ask / Deny
```

“工具可用”和“这次调用允许执行”是两道边界。前者属于工具面，后者属于权限引擎。

## 三、工具声明

工具声明分成给模型看的契约和给系统看的能力面。

### 1. 模型看到的 ToolDef

`ToolDef` 包含：

```text
name           工具名
description    用途说明
input_schema   JSON Schema
```

工具还可以提供 `prompt`，作为系统提示里的使用指南。例如搜索工具可以说明什么时候用 `grep`，什么时候用 `glob`。这段说明和 `ToolDef` 一起进入当前 Step 的上下文。

### 2. 系统执行的 Tool

所有工具实现 `Tool`：

```rust
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn input_schema(&self) -> serde_json::Value;
    fn prompt(&self) -> &str { "" }
    fn summary(&self, args: &serde_json::Value, result: &ToolResult) -> String;
    fn is_concurrency_safe(&self, args: &serde_json::Value) -> bool { false }
    fn max_result_chars(&self) -> usize { 40_000 }
    fn validate_input(&self, args: &serde_json::Value) -> Result<(), String> { Ok(()) }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult;
}
```

各方法的责任：

| 方法                    | 责任                         |
| ----------------------- | ---------------------------- |
| `input_schema`        | 告诉模型参数怎么填           |
| `validate_input`      | 在权限判定前做语义校验       |
| `execute`             | 执行操作或启动任务           |
| `summary`             | 给界面展示这一次调用做了什么 |
| `is_concurrency_safe` | 判断同批调用能否并行         |
| `max_result_chars`    | 声明文字结果上限             |

默认值保持保守：默认不并发，单个文字结果最多四万字符，参数没有额外语义校验。

### 3. 文件与命令能力面

文件工具实现 `FsTool`，交出本次调用会影响的所有路径：

```rust
pub trait FsTool: Tool {
    fn path_targets(
        &self,
        args: &serde_json::Value,
        working_dir: &Path,
    ) -> Vec<PathBuf>;
}
```

权限判定和实际执行必须使用同一套路径解析逻辑，避免判定看到的是 A 路径，工具实际写的是 B 路径。

命令工具实现 `ShellTool`，交出本次调用会执行的命令：

```rust
pub trait ShellTool: Tool {
    fn command_target(&self, args: &serde_json::Value) -> Option<String>;
}
```

危险命令识别、命令规则匹配和审批都基于这份事实。

### 4. 状态边界

工具对象是无状态调用面。跨调用存活的状态不能藏在工具对象里，必须交给对应管理者：

| 状态               | 归属                      |
| ------------------ | ------------------------- |
| 后台命令           | `BackgroundTaskManager` |
| 持久进程           | `ExecManager`           |
| 子 Agent           | 会话成员表                |
| 生命周期与读侧入口 | `TaskRegistry`          |

模型拿到的是句柄，不持有进程、连接或线程。

## 四、工具执行

一次工具调用按固定顺序执行：

```mermaid
sequenceDiagram
    participant M as 模型
    participant L as AgentLoop
    participant S as AgentToolSet
    participant P as PermissionEngine
    participant T as Tool
    participant R as TaskRegistry

    M->>L: tool_call
    L->>S: 查找工具
    L->>L: 解析 JSON + validate_input
    L->>P: 权限判定
    P-->>L: Allow / Ask / Deny
    L->>T: execute(args, ToolContext)
    T-->>L: ToolResult
    T->>R: 启动任务或资源
    L-->>M: tool_result / 任务句柄
```

### 1. 解析和校验

`arguments` 是模型逐字生成的 JSON 字符串。执行器先解析成 JSON 值；语法错误直接成为一次 `Fault` 结果，不进入工具。

随后检查：

1. 工具是否在 `AgentToolSet`；
2. `validate_input` 是否通过；
3. 文件工具交出的路径；
4. 命令工具交出的命令。

### 2. 权限判定与审批

执行器把工具名、路径、命令和来源提示整理成 `ToolFacts`。`PermissionEngine` 在内部完成危险命令识别、来源提示合并、规则匹配和危险路径检查，返回 `Allow`、`Ask` 或 `Deny`。

`Ask` 会广播 `PermissionRequired`，把 Agent 状态设为 `WaitingApproval`，等待客户端回传审批结果。取消、超时或审批通道关闭都按拒绝处理。

### 3. Hook

PreToolUse 在工具执行前运行：

- `Block` 阻止本次调用；
- `Ask` 当前只记录日志并继续，尚未接入审批等待；
- `additionalContext` 当前没有回灌位置。

PostToolUse 在工具返回后运行。它的普通输出和 `additionalContext` 会追加到工具结果，模型下一轮能看到检查结论。

### 4. 调度

权限判定按模型给出的调用顺序串行完成。执行阶段再分批：

1. 连续的并发安全调用进入并发批；
2. 并发上限是 `MAX_TOOL_CONCURRENCY = 8`；
3. 非并发安全调用单独串行；
4. 结果最后按模型原始调用顺序重排。

工具内部 panic 会被捕获并转换成普通错误结果，不终止整个 daemon。

### 5. 结果

```rust
pub struct ToolResult {
    pub content: String,
    pub images: Vec<String>,
    pub outcome: Outcome,
}
```

`Outcome` 分三类：

| 变体             | 含义                                 | 计入连续失败 |
| ---------------- | ------------------------------------ | ------------ |
| `Fault`        | 参数错误、工具内部异常               | 是           |
| `Denied`       | 不在当前工具集、权限或审批拒绝       | 否           |
| `Done { bad }` | 工具完成但结果不好，例如命令退出非零 | 否           |

文字结果超过 `max_result_chars` 时，全文写入：

```text
<data_root>/sessions/<session_id>/tools/<uuid>.txt
```

模型拿到预览、原始大小和文件路径。落盘失败时退化为纯截断，不把已经完成的调用改成失败。

## 五、长任务与持久动态工具

调用结束后，系统可能留下三种东西：什么都没有、一个有终点的任务、一个可继续操作的资源或执行体。

| 落点         | 行为                         | 例子                                         | 状态归属                             |
| ------------ | ---------------------------- | -------------------------------------------- | ------------------------------------ |
| 同步完成     | 直接返回结果                 | `file_read`、等待期内完成的 `shell_exec` | 无运行状态；shell 留终态登记行供审计 |
| 长一次性任务 | 返回任务句柄，等待终态       | 后台命令、一次性子 Agent 任务                | `TaskRegistry`                     |
| 持久资源     | 返回资源句柄，可继续读写控制 | 持久进程                                     | `ExecManager` 与 `TaskRegistry`  |
| 持久执行者   | 可派活、可休眠、可唤醒       | 子 Agent                                     | 会话成员表与 `TaskRegistry`        |

### 1. TaskRegistry

`TaskRegistry` 是长执行单元的统一登记表。`shell_exec` 的新命令从一开始就在这里登记：等待期内完成时直接把输出交回工具调用；超过等待期则保留同一个任务句柄继续运行。每条记录包含：

```text
id
agent_id
kind
name / summary
status
output
stop
started_at
```

当前 `TaskKind` 有：

| 类型                  | 说明     | 输出来源        |
| --------------------- | -------- | --------------- |
| `BackgroundCommand` | 后台命令 | 落盘文件        |
| `Process`           | 持久进程 | 内存缓冲        |
| `SubAgent`          | 子 Agent | 子 Agent 事件流 |

`TaskOutputSource` 负责读输出，`TaskStop` 负责停止。`task_list`、`task_output` 和 `task_terminate` 因此不需要理解每类任务的内部实现。

### 2. 状态

```mermaid
stateDiagram-v2
    [*] --> Running
    Running --> Done
    Running --> Failed
    Running --> Cancelled
    Running --> Idle
    Idle --> Running
```

普通后台命令使用 `Done`、`Failed`、`Cancelled` 这类终态。子 Agent 完成一轮后可以进入 `Idle`，之后继续派活；释放时删除登记行并退出成员表，`Released` 属于 Agent 生命周期，不属于 `TaskStatus`。

任务落定使用比较后写入。只有当前状态仍是非终态时才能落定，迟到的进程退出或取消回调不能覆盖先到的结果。

### 3. 通知与清理

任务完成时向所属 Agent 发送通知：

- Agent 忙时，通知进入待投递队列；
- Agent 空闲时，通知启动新一轮；
- 通知通道满时允许丢弃，任务状态仍可从 `task_list` 查询。

轮级取消只影响当前 Turn。任务自己的停止入口负责单个任务，会话销毁令牌负责清理整个会话名下的长执行单元。

## 六、运行时安装与卸载

### 1. ToolProvider

外部来源通过 `ToolProvider` 安装工具：

```rust
pub trait ToolProvider: Send + Sync {
    fn info(&self) -> ToolProviderInfo;
    fn install(&self, registry: &mut ToolRegistry) -> Result<(), String>;
}
```

Provider 只负责把工具定义装进工具池。参数校验、权限判定、执行、hook、结果处理和长任务登记都走统一执行链。

### 2. ToolOrigin 与原子替换

来源用 `ToolOrigin` 标记：

```rust
pub enum ToolOrigin {
    BuiltIn,
    Mcp { server: String },
    Plugin { id: String },
}
```

同一个来源的工具按组替换：

```text
移除该来源的旧工具
→ 校验新工具和来源风险提示
→ 写入新工具
→ 更新来源与 generation
```

校验失败时不能留下半套工具。MCP 工具按 server 替换；未来插件按插件 id 替换。

### 3. generation 与 Step 边界

工具池每次增删工具都会递增 `generation`。`AgentToolSet` 解析时记录这个值，但当前执行并不依赖全局工具池重新查账。

安装或卸载只会影响后续 Step：

1. 当前 Step 的模型声明和执行继续使用已有快照；
2. 下一个 Step 重新调用 `AgentToolSet::resolve`；
3. 新集合进入新的模型请求和执行链。

这样工具来源变化不会让同一次模型调用的声明和执行入口错位。

### 4. 卸载与存活资源

卸载工具定义不会自动等于销毁它创建出来的资源。比如移除一个 MCP server 的工具定义时，该工具之前启动的后台任务可能仍在运行。

来源卸载策略必须回答：

1. 是否停止该来源创建的运行中任务；
2. 是否保留已完成任务的输出；
3. 是否释放持久进程或子 Agent；
4. 权限展示和历史审计里如何标记已卸载来源。

这是后续插件化必须补齐的边界。

### 5. 当前实施状态

已实施：

- 内置工具注册；
- MCP 启动时安装；
- `ToolOrigin` 来源分组；
- 同来源原子替换；
- generation 与 Step 快照。

尚未实施：

- `tools/list_changed` 动态刷新；
- MCP 运行期重连和重新发现；
- 工具面变更广播；
- 插件 manifest 与安装授权；
- 来源卸载时的资源清理策略。

## 七、扩展边界

当前扩展入口是 `ToolProvider`，MCP 是第一类外部来源。

以下能力不属于工具声明：

| 扩展          | 归属           |
| ------------- | -------------- |
| Skill         | 提示与工作流程 |
| Slash command | 客户端触发     |
| Hook          | 生命周期干预   |
| Agent 角色    | 工具筛选策略   |

第三方工具包、manifest、安装授权、能力代理和 WASM Provider 属于后续插件阶段。它们必须复用统一执行链，不能绕过参数校验、权限引擎、hook、结果处理和任务登记。

## 八、附录：内置工具清单

| 组         | 工具                                                                                                                  |
| ---------- | --------------------------------------------------------------------------------------------------------------------- |
| 文件       | `file_read`、`file_write`、`apply_patch`                                                                        |
| 搜索       | `glob`、`grep`                                                                                                    |
| 命令       | `shell_exec`：前台等待、自动转后台、显式后台、持久进程                                                              |
| 时间       | `current_time`                                                                                                      |
| 用户交互   | `ask_user`                                                                                                          |
| 长任务     | `task_list`、`task_output`、`task_terminate`                                                                    |
| Agent 管理 | `spawn_agent`、`fork_current`、`send_to_agent`、`release_agent`                                               |
| 网络       | `web_fetch`、`web_search`                                                                                         |
| 知识库     | `document_list`、`document_read`、`document_append_block`、`document_update_block`、`document_delete_block` |
| 外部       | MCP server 动态发现的工具                                                                                             |

`web_search` 只有配置 Tavily 凭据后才注册。其余内置工具随 `ToolRegistry::new()` 建立。
