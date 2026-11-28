# Web 桌面端（wem-web，Electron）

## 这个端是做什么的

终端界面适合「在终端里全程干活」：启动快、省资源、随手就能敲。但它能画的东西只有字符，遇到大屏阅读、翻知识库、同时在好几个面板之间切换这类场景就吃力。桌面端补的正是这一块：它有自己的窗口（用 Electron 打包），界面用浏览器那一套技术画（React），用起来就是一个正常的桌面应用。

和另外两个界面一样，它**自己不干活**。跟模型对话、执行工具、保存会话，全都在 daemon 里做。桌面端只负责两件事：把 daemon 的状态画出来，把你的操作变成请求发过去。也正因为这样，它崩了、重启了，状态一条都不会丢，重连上去接着看。

它的麻烦之处在于：Electron 天生是一堆进程，界面代码和系统能力之间有一条必须跨过去的边界。这条边界怎么划，决定了以后会不会出现「界面代码里夹着业务逻辑」这种很难回头的局面。

## 进程结构：Electron 三层加一个 daemon

一共四个进程，各司其职。

**main（Node，`src/main/`）**：管进程，不管界面。它只做两件事：daemon 生命周期和窗口管理。

daemon 生命周期是这样走的。启动时先探测端口：没在线，就去找 `wem.exe`、以 `daemon` 子命令把它拉起来（dev 模式到 `wem-rs/target/debug` 里找，打包版到 resources 目录里找；`WEM_DAEMON_BIN` 环境变量可以覆盖这个位置）。退出时**只有自己拉起来的那个才收走**（`killBackend`）：daemon 本来就是由客户端驱动、全客户端断开便会自行退休的进程，主动 kill 只是让它退得快一点；外部已经在跑的（很可能是 TUI 拉起来的）退出时不去动它。唯一例外是版本不一致，见下。

端口按 `resolveDaemonPort` 定：`WEM_PORT` 覆盖一切，其次 `WEM_ENV`（dev/prod），都没设就按本程序拉起的构建——开发版拉 `target/debug` 的 debug 构建（协议端口偏移一档，6810），打包版拉 release 构建（6809）。两端必须同源，否则桌面端和 TUI 会各自拉起一个 daemon、各写一份数据库。

鉴权这件事已经整链移除，main 里也就不再有转发 token 的职责。现在的边界是：daemon 只监听回环地址，握手时按 `Origin` 挡掉本机网页，不校验调用方身份。

版本对比也放在 main 里：把 daemon 报出来的 git 版本，和本程序编译时注入的 `__WEM_GIT_VERSION__`（在 electron.vite.config 的 define 里注入）比一比。一致就直接复用；不一致说明连着的 daemon 是旧构建、没重启，main 会把它收走重拉（`killExternalDaemon`），保证界面和 daemon 同版本同生命周期。收走的是**端口上那一个进程**：先按端口反查监听者 pid，拿不到才退回本程序拉起的子进程 pid；绝不按进程名通杀，否则用户 TUI 连着的另一个 daemon 会被一起打断。

**preload（`src/preload/`）**：界面和 Node 之间的 IPC 桥。它只暴露最小的一小面（文件操作 `electronFS`、daemon 端口 `wemDaemonPort` 等），不开通用的 Node 通道：界面上即使被注入了脚本，也拿不到整个 Node 环境。

**renderer（React，`src/renderer/`）**：全部的界面都在这儿，下面单独讲。

**daemon（`wem.exe daemon` 子命令）**：全部业务状态。renderer 崩了、重启了，状态不丢，重连上就行，它和 TUI 连的是同一个权威。

## renderer 里怎么分层

renderer 的代码分三层，依赖是单向的：**组件 → store → api**。也就是组件用 store、store 用 api，反过来一律不允许。这么分的好处是每一层只有一种变化方向：换传输方式只动 api，改交互逻辑只动组件和 store，不用满仓库去追散落的调用。

### api/：跟 daemon 说话的那一层

`ws.ts` 是这一层的基础设施，管三件事：连接管理、RPC 调用（带超时和重连）、通知订阅（`onNotification`）。其余文件按业务域组织：`agent.ts` 放会话和聊天的 RPC，`settings.ts` 放设置的 KV。

这里有两条现状要说清楚。

第一条是纪律：**renderer 全走 WS JSON-RPC，零 axios**。设置也走 WS（不走 HTTP），axios 就没有存在理由。HTTP 在整个桌面端只剩一处：main 探活用的 health 请求。

第二条是类型来源：协议形状不在 TS 里手写，由 `wem-rs/scripts/gen-ts.ps1` 从 Rust 类型生成到 `api/generated/`（加 `-Check` 卡生成物漂移）；`api/types.ts` 只留界面自己的类型，线上协议形状从生成文件里 import。

### stores/：状态住在哪里

store 用 Zustand，是全局状态。数据流向固定成一条链：

```
WS 通知  →  store 的 action 改状态  →  组件订阅 store 渲染
```

**组件不直接发 RPC**，一律走 store 的 action。这样同一个请求不会被两个组件各写一遍，状态也只有一个改动入口。几个主要的 store：

- **agentStore**：会话和消息流。`init` 里有单例守卫（防止重复订阅事件），通知按 sessionId 和 agentId 过滤。
- **folderStore**：工作空间目录，也就是文件树的根。
- **settingsStore**：用户设置，走 WS 的 `settings.get` / `settings.set` 读写。
- **布局和 tab 相关的 store**：管面板怎么摆。

还有一个当初做选择时就想要的性质：**面板卸载或切 tab，状态不丢**。状态在 store 里、不在组件里，组件销毁了状态还在；这也是选 Zustand 而不用手写 Context 的原因。

### components/：只负责画

- **agent/**：对话部分。`ChatView` 是共享渲染层，`AssistantPanel` 和 `ProjectChatPanel` 是两个容器：同一套渲染，接在两个不同的入口上。里面还包括消息流、工具卡折叠、审批卡、命令补全。
- **settings/**：模型配置表单——provider 增删改、从服务商拉取模型、上下文预算声明。另有 MCP 一节（`McpSettings`）：server 增删改，按形态切换字段（stdio 的命令/参数/环境变量，或 HTTP 的地址/请求头），保存走 `agent.config.write` 的 `mcp_servers`，每个 server 最近一次没连上的原因读 `agent.mcp.status`；保存即热重载，不用重启。
- **editor/**：知识库的块编辑器，block 模型在 UI 这一侧的实现。
- **layout/**：面板系统。

## 与 TUI 的关系：同一个 daemon 的两个消费者

两端走的是同一条 WS 协议、连的是同一个 daemon、共享的是同一批会话（事件流里带着 session_id，各自过滤自己关心的那些）。daemon 是唯一的状态权威，两端地位对等：「先开 TUI 再开桌面端」和反过来效果一样，谁先来谁负责把 daemon 拉起来，后到的直接连上。

差别只在体验层，不在能力层：

- TUI 的会话接续按**启动目录**锚定：你在哪个目录打开，就是哪个文件夹。
- 桌面端有**文件夹**这个概念：它能看到所有文件夹，并点击进入（`folders.list` 聚合出来的）。

**文件夹切换器**就是为这件事做的，位置在 FolderBar 左上角，用的是 shadcn 的 Popover：里面是最近文件夹列表（每项显示文件夹名、全路径、会话数、活跃时间，当前那个高亮），底部一项「打开其他文件夹…」走系统目录框。切换的实现在 `agentStore.openFolder`：`setDir` 换目录、按新目录过滤会话、接续该文件夹最近的会话；没有会话就留一块空地，不替用户建，第一句话发出去时会话才建立。会话列表头部同样带着过滤状态和「显示全部文件夹」的切换，语义对齐 TUI 浮层里的 scope。

还有一处现状值得记下来：**斜杠命令表现在还是两份维护的**：TUI 的 `commands.rs` 已经从协议层 `wem_protocol::wire::commands::BUILTIN_COMMANDS` 取清单，桌面端仍是各面板手写（`FOLDER_COMMANDS` / `ASSISTANT_COMMANDS`）。长期的解法是两端都从协议清单渲染，命令集自动一致，已经记在待办里。

## 待办

- **斜杠命令表统一走协议清单**：桌面端各面板改从 `wem_protocol::wire::commands` 渲染，消除双份维护。
- **文件树改为推送**：现在是展开目录时才 readdir 取内容；规划改成 daemon 侧做文件监视、经 WS 把变更推下来（思路来自 pi 笔记里的 workspace 事件流）。

