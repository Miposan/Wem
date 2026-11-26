# VSCode 插件架构

## 插件补的那一块

写代码时，用户已经在编辑器里。要在这种状态下用 agent，插件得把当前文件、选区、光标和打开的标签页送进 daemon，并把会话、审批和流式回复放在侧栏里。复制一个终端解决不了这件事。

VSCode 插件因此有三个固定职责：

1. 连接同一个 `wem daemon`，复用同一批会话与事件；
2. 在扩展宿主里采集编辑器上下文，并提供给 TUI 等本机客户端；
3. 用独立 webview 渲染适合侧栏的聊天界面。

## 进程边界

```mermaid
flowchart TB
    daemon["wem daemon<br/>Session / Agent / Tool / Provider"]
    host["VSCode Extension Host<br/>RPC 连接、daemon 托管、编辑器采集"]
    view["Webview<br/>独立 React UI"]
    tui["wem-tui"]

    host <-->|"WebSocket JSON-RPC"| daemon
    view <-->|"postMessage 桥"| host
    tui -->|"命名管道 / Unix socket<br/>读取 IDE 上下文"| host
```

daemon 是唯一状态权威。扩展宿主不保存会话事实，只做连接、转发和编辑器集成。webview 不直连 daemon，也没有自己的 WebSocket；它只向扩展宿主发 RPC，再由宿主转发。

这带来一个重要结果：VSCode 窗口重载或 webview 重载不会改变 daemon 里的会话状态。重载后插件重新拉取模型列表、会话列表和当前会话历史。

## 独立前端

`wem-vscode` 是独立 TypeScript 工程，不从 `wem-web` 源码引用组件、store、API 或样式。它维护自己的：

| 模块 | 职责 |
|---|---|
| `generated/` | `ts-rs` 从 `wem-protocol` 生成的协议类型与 RPC 常量（不手改） |
| `types.ts` | 手写的界面类型；线上协议形状从 `generated/` 里 import |
| `api.ts` | RPC 请求封装 |
| `chatState.ts` | 事件到界面状态的归约 |
| `bridge.ts` | webview 与扩展宿主的 postMessage 桥 |
| `ChatApp.tsx` | 侧栏界面与会话生命周期 |
| `index.css` | 基于 `--vscode-*` 变量的原生主题 |

设置页是另一个 webview（`webview-ui/settings/`，宿主侧 `host/settings_provider.ts`），与本页共用宿主侧的 RPC 转发。

允许两个客户端依赖同一个 daemon 协议，但不允许一个前端源码依赖另一个前端工程。桌面端和插件端的交互差异很大：一个面向大屏和知识库，一个面向窄侧栏和编辑器。共享 UI 组件容易把错误的布局假设带进来。

## 用户消息由谁插入

用户消息不由客户端乐观插入。发送后，界面先进入等待态；显示顺序由 daemon 事件决定：

```mermaid
sequenceDiagram
    participant U as 用户
    participant V as Webview
    participant H as Extension Host
    participant D as daemon

    U->>V: 输入并提交
    V->>H: session.send
    H->>D: JSON-RPC
    D-->>V: input_queued
    D-->>V: input_claimed
    V->>V: input_claimed 转成用户消息
    D-->>V: thinking/text/tool 事件
```

`input_queued` 只进入排队区；`input_claimed` 才把对应文本推进对话流。这个规则让空闲输入和忙时排队走同一套状态机，也避免客户端先本地插入一次、事件流又插入一次。

## 宿主桥

webview 与扩展宿主之间的消息按方向分这几类：

| 方向 | 消息 | 用途 |
|---|---|---|
| webview → 宿主 | `rpc` | 白名单内的 daemon RPC |
| webview → 宿主 | `ready` | 请求宿主补发当前状态 |
| webview → 宿主 | `openFile` | 打开文件并定位行号 |
| 宿主 → webview | `rpc-result` | RPC 回执 |
| 宿主 → webview | `notification` | daemon 推送 |
| 宿主 → webview | `host` | 连接状态与工作区 |
| 宿主 → webview | `ide-context` / `prefill` | 编辑器上下文与选区动作 |

宿主不知道当前会话 id。会话切换、事件过滤和上下文上报由 webview 完成；这样后续如果同一个 webview 需要展示多个会话，不需要修改宿主桥。

## daemon 生命周期

插件启动时先探测健康检查；已有 daemon 就复用。没有 daemon 时按 `wem.daemonPath`、开发目录和 PATH 查找 `wem.exe`，执行：

```text
wem daemon --host 127.0.0.1 --port <port>
```

端口由 `resolveDaemonPort` 定：`WEM_PORT` > `WEM_ENV`（dev/prod）> 扩展的运行方式（`ExtensionMode.Development` 时 6810，正式安装 6809），与 `wem-protocol` 的 `default_port()` 同源。daemon 自带退休机制：客户端断开后自行退出，不需要额外参数。插件关闭时只断开 RPC，不强行杀共享 daemon；「重启 daemon」命令也只按端口收走本端口上那一个进程。
