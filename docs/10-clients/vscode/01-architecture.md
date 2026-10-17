# 架构：进程、连接与数据流

## 为什么要做这一端

Wem 的形态是「daemon 是唯一真相，界面可以有多个」。TUI（终端流）和 Electron 桌面端（知识管理与全局对话）覆盖不到的场景，是用户一天里待得最久的那个环境——编辑器。

问题很具体：写代码的时候，人的注意力在 VSCode 里，而 agent 在旁边的终端窗口里跑。于是上下文（正在看的文件、选中的代码段）只能靠用户手动贴过去。这一端的价值就是把这层距离消掉：聊天面板长在编辑器里，当前文件与选区天然就是上下文，agent 的改动可以直接用编辑器自己的 diff 看。三个好处对应三件麻烦事——不用切窗口、不用手工搬运上下文、不用在终端里读 diff。

它同时还解决一个已经存在的需求。TUI 的 IDE 上下文功能（`wem-tui/src/ide_context.rs`）现在靠「借道 Codex 官方扩展的 IPC」实现，前提是用户装了 Codex 扩展；而候选路径里本来就给 Wem 自己预留了位置（`\\.\pipe\wem-ide-ipc` / `~/.wem/ipc/wem-ide-ipc.sock`）。VSCode 端把这个 IPC 的服务端供上以后，TUI、以及将来任何本地客户端，立刻从「借道」变成「自家链路」，不再依赖别人的扩展。

## 这个端是什么

- **第三种 daemon 客户端**。与 TUI、桌面端同一条 WS 协议、同一个会话池、同一批事件——先开谁后开谁效果一样，谁先来谁拉起 daemon。
- **编辑器里的聊天面板**：流式回复、工具卡、审批交互、会话管理，与另外两端同构。
- **编辑器上下文的提供者**：把「正在看的文件、光标、选区、打开的文件」采集上报（喂给模型的 `<ide-context>`），同时经 IPC 提供给 TUI 等本地客户端。
- **编辑器动作的入口**：右键把选区发给 agent、点击回复里的 `file:line` 跳到源码、用原生 diff 查看 agent 的改动。

## 这个端不是什么

先把边界划清楚，免得把不该塞进来的东西塞进来：

- **不是另一个 agent**。模型调用、工具执行、会话状态全在 daemon，插件不另存这些。插件自己的功能（编辑器集成、命令、视图）在它自己进程里——与 Electron 端「main 保持薄」同一条纪律。
- **一期不做编辑器内自动编辑**（inline diff、逐 hunk 接受/拒绝、代码补全式交互）。审查能力（hunk 接受/拒绝）属于编辑信任，排在 v0.2。
- **不做第二套 UI 体系**。聊天渲染复用 wem-web 已有的 React 栈，不重写一套 VSCode 专用组件。

## 参考了哪些现成的实现

按「在别人的实物上做功」的原则，把参考对象和借鉴点一条条列清楚：

| 参考 | 拿了什么 |
|---|---|
| [Cline](https://github.com/cline/cline)（Apache-2.0，开源 VSCode agent 插件） | webview 架构的整体形状：extension host 持逻辑 + webview 持 UI、postMessage 桥、sidebar（WebviewView）与编辑器区（WebviewPanel）双形态、单个 provider 单例管理两种视图、`retainContextWhenHidden` 保状态、平台能力经接口注入 |
| CodeWhale 的 VSCode 扩展（本仓库 temp/CodeWhale/extensions/vscode，MIT） | attach 模型的具体做法：探测（health → info 两步）、状态联合类型、StatusBar 与 webview 视图的组织、配置项设计（commandPath / host / port / 刷新间隔）、「在可见终端里启动 runtime」的透明模式 |
| [pi-vscode](https://github.com/pithings/pi-vscode)、VT Code | 「外部 Rust 进程 + VSCode 桥」的同构先例：`@pi` chat participant 承载流式 RPC 回复、编辑器状态桥、状态栏集成的做法 |
| Codex 官方扩展的 ide_context IPC 协议 | 直接沿用其帧协议与 JSON 形状（u32 LE 长度 + JSON、`ide-context` 方法、`workspaceRoot` 参数）——wem-tui 已实现客户端侧，插件做服务端侧，两边形状严丝合缝 |
| VSCode 官方 Chat Participant API（1.95+ 稳定） | 可选第二入口（`@wem` 在原生 Chat 视图里问答）——一期不做，记在工程篇的后续项 |

别人的代码能改到什么程度，这里也交代一句：Cline 是 Apache-2.0，理论上可以改，但它的架构是「agent 跑在扩展进程里」，和 Wem 的 daemon 中心不是同一个构造，改造成本大于照着它的形状自己写。所以取的是「参考结构、自写实现」；能直接复用的具体代码只有 wem 自己的东西——wem-web 的渲染栈。

## 三个进程，各管一段

先把这个端的「零件」数清楚。它由三个进程组成，每个进程能碰什么、不能碰什么划得很死：

| 进程 | 是什么 | 管什么 | 不管什么 |
|---|---|---|---|
| daemon | 已有的 wem 服务进程 | 全部业务状态：会话、agent、工具、模型 | 界面 |
| 扩展宿主（Extension Host，Node） | 插件的后台逻辑 | daemon 连接（唯一一条 WS）、RPC 转发、事件转发、IDE 上下文采集、编辑器动作、daemon 生命周期托管 | 渲染、会话状态 |
| webview | 聊天界面（浏览器环境） | 渲染消息流、输入、审批交互 | 网络、文件系统、编辑器 |

职责纪律与 Electron 端一致：**宿主薄，界面在 webview，状态在 daemon**。所谓「薄」是有具体判据的——宿主里不允许出现「会话逻辑」「消息拼接」这类业务代码，它只做三件事：转发（RPC 与事件）、采集（编辑器上下文）、托管（daemon 进程）。

看上面那张表的「管什么」和「不管什么」两列，每一样能力都只落在一个进程里，没有一样是两边都能碰的。这条边界的好处是可查：写代码时想知道某件事该放哪儿，对着这两列找就行。

```mermaid
flowchart TB
    subgraph win["VSCode 窗口"]
        host["扩展宿主（Extension Host，Node）<br/>持唯一一条 WS · RPC 转发 · 事件转发<br/>IDE 上下文采集 · 编辑器动作 · daemon 生命周期托管"]
        view["webview（React，复用 wem-web 的聊天栈）<br/>只画界面、只发请求；从不直连 daemon"]
        host -- "postMessage（请求 id 配对回程）" --> view
    end
    daemon["daemon<br/>会话 / agent / 工具 / 模型的全部状态"]
    host -- WS --> daemon
```

## webview 不直连 daemon

webview 里跑的就是浏览器环境，技术上完全允许它自己开一条 WebSocket 去连 `127.0.0.1:6809`——wem-web 的 renderer 就是这么干的。但这个端选择让宿主在中间中转。理由按重要性排，有三条：

1. **鉴权演进留路**。路线图 3.1 要给 daemon 补 Origin 校验，届时来自浏览器的握手会被限制；而 webview 的 Origin 是 `vscode-webview://…` 这类特殊值，直连模式下每次鉴权策略调整都得跟着改 webview 的白名单。宿主发起的连接是 Node 侧连接（没有浏览器 Origin 语义），不受这类调整影响。一次中转换来的是鉴权面的稳定。
2. **连接与界面解耦**。webview 会因为切 tab、窗口重载被反复销毁重建；连接要是放在 webview 里，每次重建都得重连一遍、把订阅重新放一遍。放在宿主里，连接就能活过 webview 的所有折腾。
3. **CSP 保持严格**。中转之后，webview 的 Content-Security-Policy 不需要开 `connect-src ws://...`，网络能力收在宿主一处。

## 消息形状：JSON-RPC 直通 + 状态播报

宿主和 webview 之间只有一种通道（`postMessage`），上面的消息收敛成四类：

| 方向 | 形状 | 说明 |
|---|---|---|
| webview → 宿主 | `{ kind: 'rpc', id, method, params }` | 与 daemon 的 JSON-RPC 方法名一致（`session.send`、`sessions.list`…）；宿主原样转发，不做方法级分发 |
| 宿主 → webview | `{ kind: 'rpc-result', id, result \| error }` | daemon 响应的回程 |
| 宿主 → webview | `{ kind: 'notification', method, params }` | daemon 推送（`agent.event`、`agent.error`、知识库事件）原样转发，webview 侧按会话过滤 |
| 宿主 → webview | `{ kind: 'host', state }` | 宿主自身状态：连接状态（connecting / connected / disconnected）、daemon 版本、当前 workspace 信息 |

这样设计的收益在复用上。webview 里的协议层代码（wem-web 的 `api/ws.ts`）接口可以一个字都不改——`rpc(method, params)`、`onNotification(method, handler)` 还是老样子——只把底下传输从 `new WebSocket` 换成 `postMessage` 加请求 id 配对。再往上的 store、chat-kit、ChatView 完全不知道下面是什么传输。

**方法白名单**：宿主不是一根无脑的管道，转发之前要按前缀校验——`sessions.*`、`session.*`、`agent.*`、`server.*`、`settings.*`、`documents.*`、`blocks.*` 放行，其余拒绝。它挡的是「webview 被注入脚本之后乱调 RPC」这个面，不替代 daemon 侧的安全设计。

## 事件流的过滤位置

daemon 的推送方式是：把**所有会话**的事件推给**所有连接**（每条连接配一个转发任务），客户端按 focus 自己过滤——这是现有多客户端设计。

插件跟着这个约定走：宿主把事件全部转发给 webview，webview 侧的 store 沿用 wem-web 现成的「按当前 session_id 过滤」逻辑（`agentStore.ts` 里按当前 `session_id` 过滤的那段同款）。**不在宿主做过早过滤**，理由也直接：将来一个 webview 里要同时展示两个会话（分屏）时，不用回头改宿主。

## daemon 生命周期托管

这一块的纪律和 Electron 端是同一条（`wem-web/src/main/index.ts` 里探测与托管那一段是直接参考的），分成四步：

1. **探测**：`GET /api/v1/health`（2 秒超时）。在线就直接复用，包括不是自己拉起来的那些（可能是 TUI 拉起的），退出时也不去动它。
2. **版本比对**：拿 health 返回的 `GIT_VERSION` 和插件构建期注入的版本比一比；不一致说明连着的那个常驻进程是旧构建——收走重拉（这个行为也是学 Electron 端；兜底收走只需要 `taskkill /IM wem.exe /F` 或 `pkill -f "wem daemon"`）。
3. **拉起**：spawn `wem daemon --host 127.0.0.1 --port 6809`。找 exe 的顺序是：配置项 `wem.daemonPath` → PATH 里的 `wem` → 常见安装位置（开发期直接指 `wem-rs/target/debug/wem`）。这里要记牢 daemon **由客户端驱动**：全部客户端断开、连续 10 秒无人回连，它自己就退休了（**没有开关**）。所以插件崩溃、被强杀这些「来不及打招呼」的场景并不需要插件负责——daemon 自己会收尾；插件 `deactivate` 里那一下只是把这个过程加速。
4. **就绪等待**：轮询 health，最多等 10 秒；超时就在界面上明确报错，不静默过去。

另有两条辅助路径：命令「Wem: 在终端中启动 daemon」用可见终端跑同一个命令（调试与排查用，CodeWhale 扩展的同款做法）；命令「Wem: 重启 daemon」执行的就是上面第 2 步的收走加上第 3 步的拉起。

**连接管理**：宿主一启动就连 `/ws`；daemon 还没就绪时按指数退避重连，1s 起、10s 封顶（行为对齐 `wem-web` 的 `ws.ts` 与 TUI 的重连策略）。连接状态通过 `host` 消息播报给 webview，界面上显示「已断开，重连中」。

## 多窗口与多会话

- **VSCode 窗口 = 一个 workspace = 一个客户端连接**。多个窗口各连各的（daemon 支持任意多连接），窗口之间互不干扰。
- **会话锚定按 workspace**：窗口激活时，按 workspace 根目录找该项目最近的会话接续，没有就新建一个并绑定。这和 TUI 的「启动目录锚定」、桌面端的「工作空间切换」是同一条语义；daemon 侧已经有完整支持（`sessions.list` 按 workspace 过滤，加 `create` 时绑定目录）。
- **一个窗口同时只展示一个会话**（v0.1）。切会话用面板头部的会话切换器（复用 ProjectChatPanel 的 SessionHeader 形态：Popover 列表加新建）。同一个会话被 TUI 或桌面端同时打开时互不干扰——事件是全量推送的，各自过滤。
- **多根工作区（multi-root）**：v0.1 取工作区第一个根目录做锚定；多根的完整支持（每根一个会话列表视图）留给后续。

## 激活与退出

- **激活事件**：`onView:wem.chat`（面板被打开）加 `onStartupFinished`（轻量启动：探测 daemon、注册状态栏与命令；不建 webview、不连 daemon，直到真正需要为止——避免给每一个 VSCode 窗口都加上启动开销）。
- **退出（deactivate）**：不杀 daemon（它会自行退休）；只断开连接、停掉 IPC server。
- **窗口全部关闭**：同 deactivate。daemon 在全部客户端断开 10 秒后退休（前提是这期间没有别的客户端连上来）。
