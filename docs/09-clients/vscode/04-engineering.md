# 04 · 工程：目录、构建与开发流程

> 状态：设计定稿（2026-10-02）；v0.1 已实施（类型检查 0 错误、两端构建产出正常）。实施注记见文末。
> 读完这篇你能回答：**代码放在仓库的哪里、目录怎么摆？wem-web 的聊天栈怎么才能既共享又不复制？怎么构建、怎么打包、开发时怎么起 daemon 和调试？两端的版本对不上时怎么办？还有什么留在后面做？**
> 本文定工程形态：新目录长什么样、共享代码怎么放、怎么构建打包、怎么开发调试。

## 仓库位置与目录结构

先说要放在哪里。新目录叫 `wem-vscode/`，与 `wem-rs/`、`wem-web/` 平级——这三个都是能独立构建的工程。插件不进 wem-rs 的 Cargo workspace，因为它是一个 TypeScript 项目，跟 Rust 那套构建体系没关系。

```
wem-vscode/
  package.json          # 扩展 manifest（贡献点、命令、配置项）+ 依赖
  esbuild.mjs           # 扩展宿主打包（Node 目标，external: vscode）
  vite.config.ts        # webview 前端打包（浏览器目标）
  tsconfig.json
  src/
    extension.ts        # activate / deactivate、命令注册、状态栏
    daemon.ts           # 探测 / 版本比对 / 拉起 / 就绪等待（状态机）
    rpc.ts              # WS JSON-RPC 客户端（Node 侧；移植 wem-web ws.ts 的接口）
    host/               # 宿主与 webview 的桥
      provider.ts       # WebviewView / WebviewPanel provider、消息路由与白名单
      html.ts           # webview HTML 模板（CSP + nonce + 资源 URI）
    editor/
      context.ts        # IDE 上下文采集（事件驱动快照 + 防抖）
      ipc_server.ts     # wem-ide-ipc server（照 03 的协议）
      actions.ts        # 选区动作、file:line 跳转、diff 命令（v0.2）
    webview-ui/         # 聊天前端（构建输入）
      main.tsx          # 挂载 ChatApp
      bridge.ts         # postMessage 传输（ws.ts 接口的 webview 实现）
      shim/             # 宿主适配目录（vite alias 的目标，见下）
  media/                # 图标与静态资源
  .vscode/launch.json   # F5 调试（Extension Development Host）
```

## 共享代码的形态：目录收拢 + 别名直引

这是本篇最需要解释清楚的一件事。

背景是这样：三个消费者（助手、项目、VSCode）要共享同一套聊天栈。共享这件事在工程上有过三个选项：

1. **拷贝同步**——快，但立刻产生三份漂移源（命令表双份维护的教训就在前面）。
2. **正式抽 npm 包**（workspace + 发布）——这是最终形态，但现在就抽，结构成本（仓库 monorepo 化、版本发布流程）大于收益。
3. **目录收拢 + 构建别名直引**——把共享文件在 wem-web 内收拢成一个边界清晰的子目录，wem-vscode 的构建通过别名直接引用源码；不发布、不复制、改动即时同步。

取第 3 条，理由是「按需不提前」：等第三个消费者稳定下来、或者需要对外发布的时候，再把这个目录升级成正式包，升级路径是现成的。

**收拢动作**（对 wem-web 的一次小重构，实施前确认）：把共享文件移进 `wem-web/src/renderer/src/chat/`——

```
wem-web/src/renderer/src/chat/
  kit.ts            # ← stores/chat-kit.ts
  types.ts          # ← api/types.ts
  agent-api.ts      # ← api/agent.ts（只依赖传输接口的部分）
  ChatView.tsx      # ← components/agent/ChatView.tsx（平台能力经 props 注入后）
  popover.tsx       # ← components/ui/popover.tsx
  utils.ts          # ← lib/utils.ts
  theme.css         # ← index.css + tokens.css 中聊天需要的部分（Tailwind v4 入口）
```

收拢之后，wem-web 内部改成从 `./chat/...` 引用（机械替换）；wem-vscode 的两个 alias 指过去：

- `@chat` → `../wem-web/src/renderer/src/chat`
- `@/api/ws` → `./src/webview-ui/bridge.ts`（传输替换：共享代码里 `import { wsClient } from '@/api/ws'` 原样保留，构建的时候被换成 postMessage 版）

`bridge.ts` 实现和 ws.ts 相同的接口（`rpc` / `onNotification` / `connect`），内部把消息经 `acquireVsCodeApi().postMessage` 发给宿主，再按 id 配对回程（形状见 [01-architecture.md](01-architecture.md)）。于是共享层对「下面是 WebSocket 还是 postMessage」零感知——这就是整个复用方案的支点。

**平台能力注入**（三处，见 [02-ui-interaction.md](02-ui-interaction.md)）：ChatView 的 `filePicker` prop 由 webview-ui 侧传入（经桥消息调到宿主的 `vscode.workspace.fs` / `showOpenDialog`）；wem-web 不传的时候保留原有的 Electron 路径。

## 构建

- **扩展宿主**：`esbuild src/extension.ts --bundle --platform=node --external:vscode --outfile=out/extension.js`（外部依赖只有 vscode；`ws` 若不使用 Node 内置 WebSocket，就一并打包）。
- **webview**：`vite build`（入口 `src/webview-ui/main.tsx`，输出 `out/webview/`，Tailwind v4 插件、`@chat` alias 在这个配置里）。产物由 provider 经 `asWebviewUri` 加载。
- **watch**：两个构建各自的 watch 模式（esbuild `--watch`、`vite build --watch`）；F5 起 Extension Development Host 调试宿主，webview 可以开开发者工具（Debug: Open Webview Developer Tools）。
- **CSP**：webview 模板里限制 `default-src 'none'`，脚本与样式只允许 `asWebviewUri` 产物与 nonce，`connect-src 'none'`。网络全在宿主，界面上不留出网能力（CodeWhale 扩展的 CSP 做法同款）。

## 开发期的 daemon

这一块和 wem-web 的 dev 模式是同一套路（`wem-web/src/main/index.ts:70-134` 的现成实现）：

- `wem.daemonPath` 配置优先；没配置时 dev 的查找顺序是 `wem-rs/target/debug/wem(.exe)` → PATH。
- 开发期可以直接复用外部已经在跑的 daemon——「探测优先」这个机制天然支持「cargo run 起一个、插件直接连」这种低摩擦的循环。
- daemon 日志：插件把子进程的 stdout/stderr 接到 OutputChannel「Wem」；外部的 daemon 则去读 `~/.wem/logs/`。

## 版本协商

两个版本号各管一件事，分开用（它们的语义是 [01-daemon.md](../../08-daemon/01-daemon.md) 定下的）：

- 插件启动连上 daemon 之后调 `server.info`，取 `GIT_VERSION` 与 `PROTOCOL_VERSION` 两个标识。
- `PROTOCOL_VERSION` 不匹配：面板直接显示「插件与 daemon 协议版本不一致，请升级」，不尝试工作。
- `GIT_VERSION` 不一致（开发期是常态）：警告条提示「daemon 是旧构建」，并给一个「重启 daemon」按钮（触发 [01-architecture.md](01-architecture.md) 里的收走重拉）。
- 插件对被拉起的 daemon 有最低版本要求的话，写在 package.json 的 configuration 描述里；运行时的检查以 `PROTOCOL_VERSION` 为准。

## 测试与质量

- **宿主逻辑单测**（vitest）：daemon 探测状态机（离线 / 版本不一致 / 就绪三个分支）、消息白名单路由、IDE 上下文集（selection 变化 → 快照防抖合并）、IPC server 的请求解析与 workspaceRoot 匹配。
- **webview 逻辑**：bridge 的 id 配对与重连语义单测；store 与归约逻辑在共享层已经有测试口径，不复测。
- **手动清单**（发布前跑一遍）：激活与面板、daemon 拉起的四条路径（复用 / 版本不一致收走 / 全新拉起 / 超时报错）、聊天全流程（流式、工具卡、审批、会话切换、恢复）、选区右键、`file:line` 跳转、TUI 借道 IPC 拿上下文、窗口关完 daemon 退休。
- **e2e**（`@vscode/test-electron`）：与路线图 3.8 的端到端测试一并立项，v0.1 不阻塞。

## 打包与发布

- `vsce package` 产出 `.vsix`；本地安装（Extensions 面板 → Install from VSIX）作为 v0.1 的交付形态。
- 市场发布（需要 publisher、图标、README、CHANGELOG 都就绪）作为可选的后续——先在自己和团队里用起来，发布这个决定往后放。
- 产物检查：`files` 白名单只发 `out/`、`media/`、README、LICENSE（CodeWhale 扩展的同款纪律）；用 `vsce ls` 复核一下，不含源码和 node_modules 的冗余。

## 开发顺序建议（v0.1 内部）

1. 骨架：package.json 贡献点 + provider 空面板 + daemon 探测/拉起（先把「VSCode 里能连上 daemon」跑通）。
2. 桥与传输：postMessage 桥 + bridge.ts + 共享层 alias 接通（把 wem-web 的聊天面板原样点亮）。
3. 编辑器集成：上下文采集 + 上报 + IPC server（TUI 借道切换见效）。
4. 交互补全：审批、会话管理、选区动作、状态栏、错误呈现。
5. 打磨：主题联动、CSP、版本协商、手动清单全过。

## 实施注记（2026-10-02）

下面这几条记录的是实施时和初稿的出入。有出入的地方，**按实施形态为准**：

1. **共享策略：全目录 alias 直引，物理收拢后置**。初稿写的是「先收拢进 wem-web 的 chat/ 子目录」，实施时改成了零改动 wem-web：vite/tsconfig 的 alias 把 `@/` 整个前缀指向 `wem-web/src/renderer/src/`，聊天栈（chat-kit / ChatView / agentStore 等）按原路径直引；`@/api/ws` 再用一条精确 alias 换成 bridge。收益是不碰桌面端一行代码，风险趋近于零；代价是构建耦合（wem-vscode 的构建需要 wem-web 的源码在同级目录）。物理收拢留到共享面稳定之后再做（设计要求的位置已经由 alias 达成了）。
2. **平台耦合走既有接缝，比 props 注入更宽**。初稿计划把 ChatView 的 `api/fs` 调用 props 化，实施时发现 `window.electronFS` 本来就是可注入的接缝（`api/fs` 的类型声明就是接口）：bridge 在 webview 里注入一个同形状的实现（readdir → daemon 的 `session.list_files`；showOpenDialog → 宿主对话框），ChatView 与 `api/fs` **零改动**就获得了完整能力（@ 文件候选、「+」选择器都通了）。`projectStore.dir` 由宿主状态（workspace 根）写入，会话锚定沿用 agentStore 既有的语义。
3. **`session.list_files` RPC（新增）**：webview 的 readdir 数据源——列会话工作目录一层的内容（形状对齐桌面端 `fs:readdir`：name/path/is_directory/is_file；bridge 内转 camelCase；支持绝对与相对路径，仍然限在工作目录内）。TUI 没有消费它，属于协议面的通用扩展。
4. **协议消息形状**与 [01-architecture.md](01-architecture.md) 一致（rpc / rpc-result / notification / host），另外加了三类 webview 专用的消息：`ide-context`（宿主把采集到的上下文推给 webview——**上报 daemon 这件事由 webview 侧做**，因为它持有会话 id，而宿主对会话零知识）、`prefill`（选区命令的消息）、`pick-result`（文件选择回执）。
5. **构建细节**：扩展宿主的 esbuild 输出 cjs（package.json 不加 `type: module`，否则 Node 会按 ESM 加载 .js，直接炸）；webview 的 vite 用显式的 `rollupOptions.input`（没有 HTML 入口，HTML 由 provider 生成）；产物 main.js 约 750KB（gzip 234KB，含完整聊天栈），本地加载可以接受。
6. **开发循环**：`npm run build`（两端）或 `watch:ext + watch:webview`；F5 起 Extension Development Host（launch.json 已配）；daemon 由插件按探测优先自动拉起（dev 目录探测 `../wem-rs/target/debug/wem`）。

## 后续项（不在 v0.1）

- **`@wem` chat participant**：VSCode 1.95+ 的原生 Chat 集成（`vscode.chat.createChatParticipant`），把问答/解释类的轻交互放进 VSCode 自带的 Chat 视图。评估点在于：它渲染不了 Wem 的丰富交互（审批卡、工具卡、子 agent），定位是「轻量第二入口」，不是面板的替代。
- **multi-root 工作区**：每根一个会话锚定。
- **编辑器区 panel 与 hunk 审查**：随编辑信任设计（[08-edit-trust.md](../../04-agent-loop/08-edit-trust.md)）推进。
- **诊断上下文**：见 [03-editor-integration.md](03-editor-integration.md)。

---

**上一篇** [03-editor-integration.md](03-editor-integration.md)（编辑器上下文的采集与动作入口）。到这里这组就讲完了：从「为什么要做这一端」（[README.md](README.md)）到进程与连接（01）、界面与交互（02）、编辑器集成（03）、工程形态（04）。
