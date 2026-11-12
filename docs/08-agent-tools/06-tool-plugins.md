# App 协议与工具扩展

App 是工具系统的能力包协议。它回答三件事：

```text
这组能力叫什么
从哪里安装
对外有哪些 operation
```

模型仍调用具体 operation；App 给系统提供目录、归组、状态和授权边界。所有执行继续走同一条工具执行链。

## 一、当前边界

当前已实施：

```text
ToolAppId
ToolSpec
ToolEntry
ToolAppView
app_list / app_get
ToolOrigin
Runtime 协议操作
来源原子替换
generation
MCP 工具按 mcp:<server> 归组
TaskRegistry 的开放 TaskKind（子 Agent 使用会话域，不用 ToolAppId）
内存 TaskProgress 和 state_ref 字段
```

暂缓：

```text
插件 manifest
安装授权
MCP 运行期刷新
通用 App 生命周期
通用 App 对象持久表
capability broker
WASM 运行时
```

这些暂缓项等真实需求出现再设计。当前先把内置能力和 MCP 纳入同一目录与执行链。

## 二、App 与 operation

App 是稳定能力包，operation 是模型可调用的动作。

```text
builtin:filesystem
  file_read
  file_write
  apply_patch

builtin:shell
  shell_exec

builtin:tasks
  task_list
  task_output
  task_terminate

mcp:github
  mcp__github__create_issue
  mcp__github__list_pull_requests
```

这样拆分的收益很直接：

1. App 目录适合人和系统理解；
2. operation 保留精确 schema，适合模型调用；
3. 权限规则仍按工具名和事实判定；
4. 来源替换按 server 或插件单位执行。

`ToolAppId` 的格式：

```text
builtin:<name>
mcp:<server>
plugin:<id>
```

运行时协议操作不属于 App，因此没有 `ToolAppId`。

## 三、注册表条目

每个 operation 在 `ToolRegistry` 中是一条 `ToolEntry`：

```text
ToolAppId          所属 App；运行时协议操作为 None
ToolHandler        Plain / Fs / Shell 执行形态
ToolOrigin         安装来源
provider_verdict   外部工具附带的静态风险结论
ToolSpec           name / overview / description / schema / usage
```

字段职责：

| 字段 | 回答 |
|---|---|
| ToolAppId | 能力属于哪个 App；运行时协议操作没有 App |
| ToolHandler | 执行前要交出什么事实 |
| ToolOrigin | 从哪里安装、按什么单位替换 |
| provider_verdict | 外部来源给出的静态风险结论 |
| ToolSpec | 模型和目录看到什么 |

`ToolHandler::Plain` 是普通工具。文件工具实现 `FsTool`，交出路径事实；命令工具实现 `ShellTool`，交出命令事实。权限引擎只消费这些事实，不让工具自判放行。

`ToolOrigin` 是安装来源：

```rust
pub enum ToolOrigin {
    BuiltIn,
    Runtime,
    Mcp { server: String },
    Plugin { id: String },
}
```

当前内置来源直接注册；MCP 来源在 daemon 启动时连接并安装；插件来源留给后续 manifest 阶段。

## 四、App 状态目录

`ToolRegistry` 派生 `ToolAppView`，模型通过两个只读工具查询：

```text
app_list    列出 App、标题和状态
app_get     查询一个 App 的 operation 目录与不可用原因
```

当前状态只有两种：

```text
Ready          operation 可用
NeedsConfig    存在配置缺口
```

例子：

```text
builtin:web
  web_fetch     available
  web_search    unavailable: missing Tavily configuration

builtin:knowledge
  document_*    unavailable: knowledge storage is not configured
```

查询目录不等于授权。真正执行仍要：

```text
进入当前 AgentToolSet
通过参数校验
通过 PermissionEngine
必要时等待用户审批
```

App 状态只解释能力面，不改变权限。

## 五、来源安装与替换

```mermaid
sequenceDiagram
    participant D as daemon
    participant P as Provider
    participant R as ToolRegistry
    participant A as AgentRuntime

    D->>P: connect
    P-->>D: tools/list
    D->>R: validate
    R->>R: replace origin atomically
    R-->>A: next Step resolves new AgentToolSet
```

替换规则：

```text
校验名称、schema 与来源风险提示
拒绝同一批内的重复名称和其他来源的同名冲突
全部通过后移除同来源旧集合
写入新集合；空集合同时下线来源
只递增一次 generation
```

当前 Step 的工具声明和执行入口已经冻结，不受安装影响。下一个 Step 重新解析 `AgentToolSet`。

MCP 当前只在启动时安装。运行期重连、`tools/list_changed`、连接状态展示和工具面广播尚未实施。

## 六、长期对象接口

未来有些 App 会创建有进度的对象：

```text
索引构建
浏览器会话
下载任务
构建图
```

这类对象分两层：

```text
App 私有状态    索引图、tab 树、cookie、下载分片
Task 控制面     id、状态、进度、输出、停止、归属
```

App operation 创建对象时可以登记到 `TaskRegistry`：

```text
TaskKind::new(ToolAppId, kind)
summary
TaskOutputSource
TaskStop
state_ref
```

`TaskProgress` 是内存小投影：

```text
message
current
total
```

进度只给界面和 `task_list`，不唤醒模型；终态才由 `TaskGuard::finish` 通知 Agent。

`state_ref` 指向 App 自己的状态存储，例如：

```text
apps/indexer/objects/index-1
apps/browser/objects/browser-1
```

当前没有通用 App 对象持久表。后台命令继续写 `background_tasks`，子 Agent 继续写 `agents`。等第一个真实复杂 App 出现，再根据它的恢复需求设计持久化。

## 七、未来插件要补什么

插件阶段需要解决四类问题。

### 1. 清单与安装授权

manifest 至少要声明：

```text
插件 id 与版本
运行方式
提供的 App 与 operation
需要的文件、网络、secret 权限
```

安装时向用户展示并确认。清单声明能力，不直接获得能力。

### 2. MCP 生命周期

需要补：

```text
运行期重连
tools/list_changed
连接状态
工具面变更广播
```

### 3. 复杂对象恢复

第一个真实 L2 App 出现后，再定义：

```text
App 私有状态存储
持久控制面字段
output / stop 恢复协议
终态通知 claim
```

### 4. 能力代理

第三方进程不能直接拿完整 `ToolContext`。未来文件、网络和 secret 应通过受控能力代理访问，并继续接受权限引擎判定。

## 八、边界

当前不做：

```text
不加载第三方 .so / .dll 进 daemon
不让插件自判权限
不把 Skill、Slash command、Hook 硬塞成 Tool
不提前建通用任务持久表
不提前实现通用 App 生命周期
```

插件化要保住四件事：

```text
内核稳定
权限可信
历史可审计
多客户端看到同一个工具面
```
