# 插件系统基础方案

Wem 最终会同时出现三类扩展需求：

- 增加一个外部工具，例如 GitHub、数据库或本地分析器；
- 给某个工具提供专用界面，例如任务进度、配置页或结果卡片；
- 替换内核中的某个基础能力，例如模型适配器、存储后端或上下文策略。

这三类需求不能共用一个“动态加载 Rust 代码”的机制。基础方案把它们分成三层：

```mermaid
flowchart TB
    user["插件发行包"]

    subgraph kernel["内核扩展"]
        trusted["可信 Rust 插件<br/>编译期链接"]
    end

    subgraph app["App 插件"]
        process["独立进程<br/>stdio / WS"]
        registry["AppRegistry<br/>operation 目录"]
    end

    subgraph ui["UI 插件"]
        uiHost["TS UiHost"]
        slots["SlotRegistry"]
    end

    user --> trusted
    user --> process
    user --> uiHost
    process --> registry
    registry -.->|"app_id + operation"| slots
    uiHost --> slots
```

三层各自有独立的生命周期、失败边界和信任级别。插件可以只实现其中一层，也可以把后端 App 和 UI 视图放在同一个发行包里。

## 1. 内核扩展

内核扩展是 Wem 自己维护的可信代码，直接编译进 daemon。Provider、存储、上下文组装、权限策略等基础能力属于这一层。

它使用 Rust trait 或构造函数组合，不提供第三方动态库 ABI：

```rust
pub trait KernelPlugin: Send + Sync {
    fn id(&self) -> &str;
    fn requires(&self) -> &[&str];
    async fn start(&self, ctx: &PluginContext) -> Result<(), String>;
    async fn stop(&self) -> Result<(), String>;
}
```

这一层解决的是编译期装配问题。插件之间的依赖使用稳定插件 id，不使用 Rust 类型名。宿主按依赖关系启动插件，发现循环依赖时直接报错。

内核插件分为两类：

- 必需插件启动失败时，daemon 启动失败；
- 可选插件启动失败时，插件进入 `Failed`，其他能力继续运行。

内核插件可以访问 `Session`、`TaskRegistry` 等内部对象，因此只允许第一方代码进入。第三方插件不能获得这一权限。

## 2. App 插件

App 插件是第三方工具的主要扩展方式。它运行在独立进程中，通过 App 协议与 daemon 通信，不链接 Wem 的 Rust 类型，也不直接持有 `SessionManager`。

进程边界带来三个直接收益：

- 插件可以使用 Rust、TypeScript、Python、Go 等任意语言；
- 插件崩溃只影响自己的 App；
- 插件卸载和升级可以通过停止旧进程、启动新进程完成，不涉及 Rust 动态库卸载。

### 2.1 插件声明

安装包首先提供一份静态 `PluginPackageManifest`：

```rust
pub struct PluginPackageManifest {
    pub id: String,
    pub version: String,
    pub protocol_version: u32,
    pub requires: Vec<String>,
    pub capabilities: Vec<String>,
    pub backend: Option<PluginBackendSpec>,
    pub ui: Option<PluginUiSpec>,
}

pub struct PluginBackendSpec {
    pub command: String,
    pub args: Vec<String>,
    pub protocol: String,
}

pub struct PluginUiSpec {
    pub entry: String,
    pub protocol: String,
}
```

`capabilities` 只声明插件打算使用哪些宿主能力，例如：

```text
workspace.read
workspace.write
network
process
secret:github
```

声明能力不等于获得授权。实际调用仍经过权限引擎和用户授权。

### 2.2 运行时握手

App 协议沿用现有 `AppManifest`、`AppOperationSpec`、`AppResult`、`AppInvocationHandle` 和 `AppEvent`。插件进程启动后先完成握手：

```text
initialize(protocol_version, workspace, granted_capabilities)
  → AppManifest
  → Running
```

宿主校验插件声明的 App id、版本、operation schema 和能力要求。全部通过后，才把 operation 安装进 `AppRegistry`。

进程传输先使用 stdio JSONL。每行是一份完整 JSON 消息，包含：

```text
request_id
kind
operation
payload
```

后续可增加 WebSocket 传输，协议对象不变。传输适配层属于宿主，不进入 App 的业务实现。

### 2.3 调用和长任务

```mermaid
sequenceDiagram
    participant A as AgentLoop
    participant H as AppHost
    participant P as App 插件进程
    participant T as TaskRegistry
    participant C as TS 客户端

    A->>H: invoke(operation, input)
    H->>P: invoke request
    P-->>H: Accepted(handle)
    H->>T: register task
    H-->>A: task handle
    P-->>H: Progress / Output
    H->>C: AppEvent
    P-->>H: Completed(result)
    H->>T: settle task
    H-->>A: completion notice
```

短任务可以直接返回 `Completed(AppResult)`。长任务返回 `Accepted(AppInvocationHandle)`，之后通过进度、输出、完成和失败事件推进状态。

`AppHost` 负责：

- 插件进程的启动、停止、超时和崩溃检测；
- invocation 生命周期；
- `Cancel` 和 `Shutdown`；
- 将长任务投影到 `TaskRegistry`；
- 将 AppEvent 转换为客户端可见事件。

插件负责：

- 自身业务状态；
- 自身持久化；
- operation 的实际执行；
- 取消处理和资源释放。

宿主不提供通用 KV、snapshot 或恢复协议。插件需要持久化时，由插件自己决定存储格式和位置。

### 2.4 插件目录更新

App 插件安装、卸载、重连或 operation 列表变化时，`AppRegistry` 以来源为单位原子替换该插件的 operation，并递增 `apps_generation`。

当前 Step 继续使用已经冻结的 `AgentToolSet`。下一个 Step 重新解析工具面时，才使用新的 generation。这样不会在一个模型请求中途改变工具声明。

## 3. UI 插件

UI 插件是 TS 组件包，负责把已有数据渲染成界面。它不能直接连接 daemon，也不能任意读取全局 store。

### 3.1 生命周期

```ts
export interface WemUiPlugin {
  manifest: UiPluginManifest
  activate(ctx: UiPluginContext): Disposable
}

export interface Disposable {
  dispose(): void | Promise<void>
}
```

`activate` 期间完成所有注册。返回的 disposer 必须撤销：

- slot 组件；
- 工具视图；
- 事件订阅；
- 快捷键；
- 面板状态；
- 临时样式。

UI 插件卸载或热更新时，只执行自己的 disposer，不影响其他插件和会话状态。

### 3.2 UiPluginManifest

```ts
export interface UiPluginManifest {
  id: string
  version: string
  protocolVersion: number
  requires: string[]
  entries: UiPluginEntry[]
}

export interface UiPluginEntry {
  kind: 'tool-view' | 'panel' | 'settings' | 'chat-node'
  key: string
}
```

`requires` 表示 UI 插件依赖的其他 UI 插件 id。它不引用 Rust 服务名，避免前端插件被绑定到内核实现。

### 3.3 UiPluginContext

插件上下文只暴露明确的能力，不提供任意服务定位器：

```ts
export interface UiPluginContext {
  client: UiKernelClient
  slots: UiSlotRegistry
  platform: PlatformCapabilities
  events: UiEventSource
}
```

`UiKernelClient` 只提供类型化查询和命令，例如：

```text
session.list
session.subscribe
agent.subscribe
session.send
agent.cancel
session.resolve_permission
session.task_output
```

`PlatformCapabilities` 提供各宿主的原生能力：

```text
openFile
openExternal
showDirectoryPicker
copyText
readClipboard
```

UI 插件不直接调用 Electron API、VSCode API 或原始 WebSocket。Web、Electron 和 VSCode 分别实现同一组平台能力。

### 3.4 Slot

第一版只定义三种 slot：

| 类型 | 行为 | 典型位置 |
|---|---|---|
| `single` | 同一位置只能有一个占用者 | 会话头部、详情主面板 |
| `list` | 多个插件按 id 和 order 追加 | 工具栏按钮、设置分区 |
| `keyed` | 按稳定 key 选择一个组件 | 工具卡、命令节点 |

建议初始 slot：

```text
sidebar.item
session.header.action
chat.node
tool.view
composer.action
settings.section
details.panel
```

注册接口保持单一：

```ts
ctx.slots.register(
  {
    name: 'tool.view',
    key: 'builtin:filesystem/read',
    order: 0,
  },
  ReadToolView,
)
```

插槽声明负责限制可用组件和 props；注册方不能写进未声明的 slot。component props 只包含只读 ViewModel、语义动作和平台能力。

暂不实现链式 slot、通用 store seat 和声明合并机制。等出现多个插件竞争同一输入区域的实际需求后，再增加 `chain`。

### 3.5 工具视图绑定

Rust App 和 TS 工具视图使用稳定键连接：

```text
app_id + operation
```

例如：

```text
builtin:filesystem/read       → ReadToolView
builtin:filesystem/edit       → DiffToolView
builtin:shell/shell_exec      → TerminalToolView
mcp:github/create_issue       → GenericToolView
```

未注册专用视图时使用通用工具卡。UI 插件缺失不能让会话页面失效，也不能阻止工具调用。

## 4. 插件包结构

一个插件发行包可以同时包含后端和 UI：

```text
plugin:github/
  plugin.json
  backend/
    server.js
  ui/
    client.js
```

`plugin.json` 描述安装信息：

```json
{
  "id": "plugin:github",
  "version": "1.2.0",
  "protocolVersion": 1,
  "requires": [],
  "capabilities": ["network", "secret:github"],
  "backend": {
    "command": "node",
    "args": ["backend/server.js"],
    "protocol": "app-jsonl-v1"
  },
  "ui": {
    "entry": "ui/client.js",
    "protocol": "wem-ui-v1"
  }
}
```

后端和 UI 都是可选的：

- 只有 `backend`：提供工具，使用通用界面；
- 只有 `ui`：给已有 App 或会话增加面板；
- 两者都有：通过 `app_id` 和 operation 名关联。

## 5. 组合和加载

插件组合继续使用 `wem.json` 中的数组，不新增第二套配置文件：

```json
{
  "plugins": [
    { "id": "builtin:filesystem", "enabled": true },
    { "id": "builtin:shell", "enabled": true },
    { "id": "plugin:github", "enabled": true },
    { "id": "wem.ui.tool.shell", "enabled": true }
  ]
}
```

启动顺序：

```text
加载内置内核插件
  → 启动必需内核插件
  → 加载 App 插件声明
  → 建立 AppRegistry generation
  → 组合客户端 UI 插件图
  → 激活 UI 插件
  → 启动会话
```

App 插件在首次使用其 operation 时启动，不必随 daemon 一起拉起。UI 插件随客户端启动图激活；纯面板型 UI 插件可以延迟到第一次打开时加载。

Web/Electron 可以从受信任的本地插件目录加载 UI bundle。VSCode 的 UI 插件必须静态编入扩展产物，避免违反 webview 的 CSP 和扩展信任模型。

## 6. 状态和失败边界

| 状态或资源 | 所有者 |
|---|---|
| 插件身份、版本、安装目录和信任级别 | daemon 插件目录 |
| App operation 目录和 generation | `AppRegistry` |
| App 进程、invocation 和取消 | `AppHost` |
| 后台任务控制面 | `TaskRegistry` |
| 插件内部业务状态 | 插件自己 |
| 会话、Agent、历史和控制事件 | Rust 内核 |
| ViewModel 和客户端订阅 | TS client |
| 折叠、草稿、滚动和选中 | UI 组件 |

失败处理：

- 必需内核插件失败：daemon 启动失败；
- 可选内核插件失败：标记插件失败，其他能力继续；
- App 插件崩溃：标记 App `Failed`，正在进行的长任务结束并留下明确错误；
- UI 插件激活失败：撤销该插件已经提交的贡献，保留应用壳和通用组件；
- UI bundle 缺失或版本不匹配：使用通用视图，并记录协议错误。

## 7. 安全边界

第三方 App 插件默认只能通过宿主提供的协议访问资源。以下对象不进入插件 API：

- `Session`、`SessionManager`；
- `AppRegistry`；
- `TaskRegistry`；
- 数据库连接；
- 事件广播器；
- 其他 App 的实例和状态。

插件请求文件、网络、进程和 secret 时，由宿主代理执行权限判断。插件从宿主收到的 context 只包含：

```text
session_id
agent_id
workspace
granted_capabilities
cancellation token
invocation handle
```

UI 插件的代码运行在客户端进程中，只获得类型化 kernel client 和平台能力。UI 插件不能读取任意本地文件，也不能绕过 kernel 直接执行工具。

## 8. 对 DeepSeek Harness 的取舍

值得采用的部分：

| 设计 | Wem 的用法 |
|---|---|
| 声明式插件组合 | 由 `wem.json` 决定加载哪些内核、App 和 UI 插件 |
| manifest 描述依赖和平台 | 依赖使用插件 id，启动前检查协议和依赖 |
| 激活返回 disposer | Rust 和 TS 插件都使用统一清理模型 |
| 类型化 slot | 只实现 `single`、`list`、`keyed` 三种 |
| 宿主面与客户端面分离 | 同一发行包通过 `app_id` 连接 Rust 后端和 TS 视图 |
| 宿主组合客户端启动图 | Web/Electron 使用组合后的静态 UI 插件图 |

不适用的部分：

- 不把 Cordis 或等价的通用依赖注入框架放进 Rust 内核；
- 不让第三方插件实现宿主内部 Rust trait；
- 不让 VSCode webview 动态下载和执行任意远程 JavaScript；
- 不为每个小功能拆成独立 npm 包；
- 不提前实现链式 slot、复杂 store seat 和插件优先级冲突仲裁；
- 不提供通用插件 KV、snapshot 和恢复协议。

## 9. 实施阶段

### 阶段一：静态插件契约

- 定义 `PluginPackageManifest`、`PluginBackendSpec` 和 `PluginUiSpec` 的协议类型；
- 在 `wem.json` 增加插件组合数组；
- 为 Rust 内核建立依赖解析、启动、失败和 disposer 模型；
- 先让内置 App 通过同一份 manifest 暴露 operation。

### 阶段二：TS UI Host

- 建立 `UiPluginManifest`、`UiPluginContext` 和 `WemUiPlugin`；
- 实现 `single`、`list`、`keyed` slot；
- 把工具视图注册改为 `(app_id, operation)`；
- 给 Web 和 VSCode 分别实现 `PlatformCapabilities`；
- 未注册视图统一回退到通用工具卡。

### 阶段三：外部 App

- 实现 stdio JSONL 的 `ProcessApp`；
- 将 `ProcessApp` 适配到现有 `ToolApp` 和 `AppHost`；
- 完成 initialize、invoke、cancel、shutdown 和崩溃恢复；
- 用一个独立示例插件验证 operation 发现、长任务和事件；
- 让外部 App 和 MCP 共用按来源原子替换的注册表机制。

### 阶段四：安装和信任

- 增加插件包的版本、hash 和来源记录；
- 运行时校验协议版本、依赖、operation schema 和能力声明；
- 增加启停、重新加载和失败诊断；
- 明确 Web/Electron 与 VSCode 各自的 UI bundle 加载策略。

## 10. 暂不进入基础方案

- 第三方 Rust 动态库；
- 任意进程的在线安装市场；
- 第三方 UI bundle 的远程动态加载；
- WASM 插件运行时；
- 通用的插件状态存储和恢复接口；
- 插件之间的直接进程通信。

这些能力只有在外部 App 协议、权限代理和失败恢复稳定后再设计。基础方案先保证插件边界清楚、进程可隔离、UI 可回退，并且当前 Step 的 App 和工具集合不会被热更新破坏。
