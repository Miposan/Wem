# 编辑器集成

## IDE 上下文的采集

模型要帮你改代码，就得知道你此刻在看哪个文件、光标停在哪、选中的是哪几行。这些在你脑子里很清楚，在模型那一边是一片空白，你不说它就不知道。所以插件要做的第一件事，是把它们采集出来，做成一份结构化的快照。

**采集什么**（一份快照，四个字段）：

- 当前活动文件：绝对路径 + 语言 ID
- 光标位置：行、列
- 选区：有选中时给起止行与文本（无选区为空）
- 打开的文件列表：各文件的路径与是否脏（dirty）

**采集方式**：事件驱动地维护一份内存快照，不做轮询。它监听 `onDidChangeTextEditorSelection`、`onDidChangeActiveTextEditor`、`onDidChangeVisibleTextEditors` 三个事件，再用 500ms 防抖把连续的变化合并起来：拖动选择、连续切文件这一串动作只算一次。采集放在扩展宿主里完成，因为 `vscode.window.activeTextEditor` 这类 API 只在宿主可用。

**形状基准**：JSON 形状以既有客户端为准。wem-tui 的 `ide_context.rs` 已经按 Codex 协议实现了解析（数据模型与字段命名都跟 Codex 的 ide_context 一致），插件这边产出的 `ideContext` 对象必须和那个解析兼容：两边共用一种形状，不做第三套。

```mermaid
flowchart TB
    ed["编辑器里的状态<br/>正在看的文件、光标、选区、打开的文件"]
    host["扩展宿主<br/>采集（防抖 500ms，只发增量）"]
    view["webview<br/>持有会话 id"]
    daemon["daemon<br/>喂给模型的 &lt;wem_context source=&quot;ide&quot;&gt;"]
    ipc["IPC server（命名管道 / unix socket）<br/>\\.\pipe\wem-ide-ipc 或 ~/.wem/ipc/wem-ide-ipc.sock"]
    tui["TUI 等本地客户端"]
    ed --> host
    host -- ide-context --> view
    view -- 上报 --> daemon
    host --> ipc --> tui
```

## 去向一：上报 daemon（喂给模型）

采集出来只是第一步，还得送到模型眼前。这条路是：

插件宿主采集 → webview 渲染成 `<wem_context source="ide">` 块 → `session.update_context` RPC（`UserContext.ide_context` 字段）→ daemon 组装上下文时把它放进环境段（`MessageKind::Environment`，不落流，每次组装现取现用）。

**上报时机**：快照一变（防抖之后）就上报，而不是等到发消息的时候才报。为什么这么定？因为环境注入区本来就是为了「变化即时注入、下一轮生效」设计的（环境注入规则表里写着：时效敏感项变化时注入）。这样一来，模型无论什么时候被唤醒（用户发消息、任务通知），看到的都是最新的上下文，而不是「上次发消息时」那份旧快照。每次发的只是几十字节的增量，加上 webview 侧 800ms 的节流（`ChatApp.tsx` 的 `onIdeContext`），这条 RPC 的频率完全可接受。

**daemon 侧**：环境段已经会渲染 `ide_context`（`wem-agent` 的 `context/assembly/environment.rs` 里 `initial_section` / `update_section`），这条链路是通的。

## 去向二：IPC server（供 TUI 等本地客户端拉取）

同一份快照还有第二个消费方。TUI 的 `ide_context.rs` 已经实现了客户端侧：它会并行探测几个候选路径，向第一个连上的服务端发 `ide-context` 请求（参数 `workspaceRoot`），把 `result.ideContext` 读回来。候选路径的约定（`ide_context.rs`）本来就给 Wem 自己留了位置：

- Windows：`\\.\pipe\wem-ide-ipc`
- Unix：`~/.wem/ipc/wem-ide-ipc.sock`
- 覆盖：`WEM_IDE_IPC_PATH` 环境变量（调试用）

插件在激活的时候就把这个 IPC server 起起来。这一步的意义正是前面说的切换点：从「借道 Codex 扩展」变成「自家链路」。因为候选顺序里 wem 的路径排在前面，服务端一旦就位，TUI 就会自动从 wem 拿上下文；Codex 那条路径退化成「装了别人扩展时的备选」，两条路互不干扰。

**协议**（与既有客户端一一对应，不发明新的）：帧是 `u32 LE 长度 + JSON`；请求是 `{type:"request", requestId, sourceClientId, version, method:"ide-context", params:{workspaceRoot}}`；响应是 `{result: {ideContext: {...}}}`。具体字段照 `wem-tui/src/ide_context.rs` 里的请求构造与响应解析。

**多窗口**：VSCode 的每个窗口是一个独立的扩展宿主进程，而命名管道 / Unix socket 的同一个路径只能被一个进程监听。所以规则是：**第一个激活的窗口成为 server**，其余窗口监听失败就静默降级——只是不提供 IPC 能力，不影响它自己的功能。server 收到请求时会按 `workspaceRoot` 核对自己窗口的工作区：匹配就返回本窗口的快照，不匹配就返回空结果（客户端遇到这种情况的降级路径是 `None`，已经容错）。单窗口是常态，这个简化够用；将来真要跨窗口聚合再另外商量。

**只读与安全**：这个 server 只响应上下文读取，没有任何副作用；命名管道与 Unix socket 天然就只限本机访问。

## 编辑器动作

前两个方向都是编辑器把信息送出去；反过来，用户也能在编辑器里发起动作。

| 动作 | 入口 | 行为 |
|---|---|---|
| 发送选中代码 | 编辑器右键菜单、命令、快捷键 | 取选区文本与位置 → 面板激活 → 消息预填（引用块：文件路径与行号 + 代码 fence，用户接在后面写问题），默认问题为「请看这段代码。」；同时（防抖后）更新 IDE 上下文快照 |
| 解释这段 | 右键菜单 | 同上，但自带默认提示（「解释这段代码」），可直接回车发送 |
| 打开对话 | 命令 / 状态栏点击 | 聚焦面板（未打开则创建） |
| 供应商设置 | 命令 | 打开独立设置面板（`host/settings_provider.ts`） |
| 重启 daemon | 命令 | 按端口反查监听者 pid，只收走本端口上的那一个 daemon 再拉起（`extension.ts` 的 `wem.restartDaemon`，不按进程名通杀）；日志始终输出到 Wem 输出面板 |

**选区进消息的形状**：引用块在前（`文件路径:起止行` 加代码块），用户输入在后：一行来源、一段代码、一句问题，模型读起来和 Claude Code 的引用习惯一致。同时，结构化的那份快照（起止行列加完整选区文本）走前面那条上报链路，模型两处都能拿到信息，不依赖这个拼接格式。

## 与 diff、诊断的配合

- **diff（v0.2）**：agent 改过文件之后，命令「Wem: 查看本次改动」用 `vscode.diff` 打开原生对比（左边是改动前的快照虚拟文档，右边是当前文件）。快照数据依赖编辑信任落地；hunk 接受/拒绝也在同一份设计里。
- **诊断（v0.2 可选）**：`vscode.languages.getDiagnostics()` 得到的摘要可以当上下文用（比如「当前工作区有 3 个错误」），附在环境更新里。这是低成本高价值的一项，而且和行为框架的「改完自检」正好互补：agent 不用跑一遍全量编译，也能感知到明显的错误。是否默认开启还没定，先把方案记下来。

## 依赖清单（daemon 侧）

这一节列 daemon 那边与本链路相关的接口对象，插件侧的设计依赖它们。

1. **环境段渲染 ide_context**：`wem-agent` 的 `context/assembly/environment.rs` 里，`initial_section` 与 `update_section` 会把 `UserContext.ide_context` 原样放进 `<environment>` 段。渲染成 `<wem_context source="ide">` 标签的活儿在客户端：TUI 由 `ide_context.rs` 实现 `ContextFragment` 完成，插件由 `ChatApp.tsx` 的 `renderIdeContext` 完成。
2. **update_context RPC 的字段**：`session.update_context` 的 `UserContext` 里已经含 `ide_context`（TUI 在用），插件不需要新协议。
