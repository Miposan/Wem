# 02 · 界面与交互

> 状态：设计定稿（2026-10-02）；v0.1 已实施（构建通过，见文末实施注记）。
> 读完这篇你能回答：**聊天界面为什么能直接复用 wem-web 那一套代码、卡在哪几个地方？面板有几种形态、webview 被销毁后怎么恢复？审批、状态、命令这些交互长什么样？哪几件事这个端明确不做？**
> 本文讲两件事：聊天界面的复用什么、怎么接；以及这个端特有的交互面（面板形态、审批、状态、命令）。

## 复用策略：一套聊天栈，三个消费者

wem-web 的聊天代码现在已经在服务两个界面（助手面板、项目面板），而且它的结构本来就是按「可共享」组织的——`chat-kit.ts` 的文件头注释就写明「零 zustand、零 API 依赖，两个 store + ChatView 共用」。VSCode 端要做的是成为第三个消费者。复用分三层：

| 层 | 文件 | 复用方式 | 需要改什么 |
|---|---|---|---|
| 领域内核 | `stores/chat-kit.ts`（事件归约、历史重建、条目模型） | 原样 | 无（零平台依赖） |
| 协议层 | `api/types.ts`（手工对齐 Rust 的类型） | 原样 | 无 |
| 传输层 | `api/ws.ts`（JSON-RPC 客户端） | 换传输实现 | WebSocket → postMessage 桥（接口与调用方不变） |
| 状态层 | `stores/agentStore.ts`（去掉项目切换相关） | 原样为主 | 目录锚定改由宿主提供 workspace 路径 |
| 视图层 | `components/agent/ChatView.tsx` + `ui/popover.tsx` + `lib/utils.ts` | 原样 | 三个平台耦合点经 props 注入（见下） |
| 主题 | `index.css` / `tokens.css`（Tailwind v4 变量） | 原样打包 | 暗色 class 与 VSCode 主题联动 |

**平台耦合点一共三处**（已逐一核对过），三处都从 props 注入，不改共享代码：

1. **@ 引用的文件候选**（`ChatView.tsx:132-137`）：现在走 `isElectron()` + `readDir()`
2. **「+」选文件**（`ChatView.tsx:274-277`、438）：现在走 `showOpenDialog()`
3. **传输**（`api/ws.ts:188-191` 拼 URL）：换成 postMessage

做法是这样：ChatView 增加一个可选的 `filePicker` prop（`{ list(dir): Promise<Entry[]>; pick(): Promise<string[]> }` 两个方法），不传的时候保留现有的降级（候选为空、按钮隐藏）。于是 wem-web 的行为一个字都不用动，VSCode 端传进来的是 VSCode 的实现（`vscode.workspace.fs.readDirectory`、`vscode.window.showOpenDialog`，经宿主消息通道走到）。这是 Cline 的 HostProvider 思路的最小版：不为「可能的差异」预付抽象，只为已经确认的三处开注入口。

**比全量复用少的东西**：知识库编辑器、文件树、工作区面板、文档 @ 引用（VSCode 里没有「文档」这个概念，@ 引用退化成了文件引用）。所以 v0.1 的面板是「聊天 + 编辑器原生能力」，不是桌面端的移植。

## 面板形态

- **侧边栏视图（v0.1）**：Activity Bar 放一个 Wem 容器，里面是聊天 WebviewView。常驻形态，写代码时随手就能看见。开启 `retainContextWhenHidden`（切走不销毁）以减少重建——但重建那条路同样要能走通（见下）。
- **编辑器区面板（v0.2）**：命令「Wem: 打开对话面板」在编辑器区开一个大屏 WebviewPanel，适合长对话与审查场景。两种形态共享同一个前端 bundle、同一份状态源（daemon）；宿主侧用一个 provider 单例管理两种视图（Cline 的 VscodeWebviewProvider 结构）。

**webview 重建路径**：状态的权威在 daemon，所以 webview 被销毁再打开之后，拉 `sessions.list` 加 `session.get`，用 `rebuildEntries` 把界面重建出来（和 TUI 的 `/resume`、Web 的会话恢复是同一条路，代码已经存在）。有一种情况会丢东西：流式输出正在进行时重建，当前那段还没落盘的增量文本会丢——这个窗口被接受下来（和 TUI 断线重连的 15 秒放弃逻辑是同类情况），而 `retainContextWhenHidden` 把它的发生频率压到接近零。

## 聊天交互面（v0.1 范围）

这些交互和另外两端同构，差异只在承载：

- **消息流**：流式正文、thinking 折叠、工具卡（状态点 + 参数摘要 + 结果折叠）、连续同名工具折叠——全部来自共享的 ChatView，不改。
- **输入卡**：多行输入、`/` 命令补全、`@` 文件引用（接的是 VSCode 的文件选择）、↑ 历史、模型 / 思考档位 / 上下文用量选择器。
- **会话管理**：头部的会话切换器（Popover 列表 + 新建 + 删除）；会话按 workspace 锚定自动接续（见 [01-architecture.md](01-architecture.md) 的「多窗口与多会话」）。
- **审批**：面板内的审批卡（与 Web 端同款），显示工具名、风险标签、完整的 command / path（对齐 TUI 完善包 2.1 的同项改动），四个决定按钮 + 键盘 `y` / `a` / `n` / `Esc`（与 TUI 键位一致）。审批卡出现时面板上会给个角标提示——用户这时候可能正看着编辑器，而不是面板。
- **命令表**：复用 Web 端的 COMMANDS 常量（同一个源文件），不做第三份。命令表协议下发（路线图 3.3）落地之后，三端一起切过去。

## 编辑器特色交互

详细机制在 [03-editor-integration.md](03-editor-integration.md)，这里只列界面上看得见的部分：

- **右键菜单**（编辑器选区）：「Wem: 发送选中代码」（把选区作为上下文加消息发进面板）、「Wem: 解释这段」。
- **状态栏**：运行中显示指示（`$(sync~spin) Wem`，点击打开面板）；空闲时显示连接状态点。
- **文件引用跳转**：模型回复里的 `file:line`（行为框架 1.6 的答复格式）渲染成链接，点击跳到对应位置。
- **改动查看（v0.2）**：agent 改了文件之后，用 VSCode 原生 diff 打开（`vscode.diff` 命令加两个虚拟文档）；hunk 审查（接受/拒绝）等编辑信任设计（[08-edit-trust.md](../../04-agent-loop/08-edit-trust.md)）落地后接进来。

## 主题

webview 跟随 VSCode 主题，不独立切换：

- 宿主监听 `onDidChangeActiveColorTheme`，把 `vscode-dark` / `vscode-light` / `vscode-high-contrast` 映射成 webview 根节点上的 `.dark` class（用的是共享 tokens.css 里既有的切换机制，`theme.tsx:32-34` 同款）。
- 代码高亮：ChatView 现在硬编码 github-dark 主题（`ChatView.tsx:21`）——改成随暗/亮切换两套（顺手修掉 wem-web 在亮色下的同款问题）。
- `prose` 类当前没生效（仓库没装 typography 插件，已核对过）——在共享层补 `@tailwindcss/typography`，或者换成手写样式，两个消费者一起受益。

## 中继提示与错误呈现

- **连接状态**：宿主断连时，面板顶部显示一条细提示「daemon 已断开，重连中…」（对齐 TUI header 的连接点语义）；重连成功自动消失，不用手点。
- **daemon 未安装 / 启动失败**：面板空态直接给两条出路——「指定 wem 可执行文件路径」（打开设置）、「查看输出日志」（打开 OutputChannel「Wem」）。
- **daemon 版本不一致的旧进程**：与 Electron 端同款提示（版本号对比加自动收走重拉，见 [01-architecture.md](01-architecture.md)）。

## 明确不做（v0.1）

- 编辑器内联编辑（代码透镜、inline diff、ghost text）——审查能力在 v0.2 按编辑信任设计接。
- 知识库文档编辑（Loro/block 编辑器）——那是桌面端与 Web 的领地。
- 语音输入——已经有实现（`useVoiceInput.ts`）但全仓库无引用，本端不引入。
- 独立主题切换——跟随 VSCode。

---

**上一篇** [01-architecture.md](01-architecture.md)（进程、连接与数据流）。**下一篇** [03-editor-integration.md](03-editor-integration.md) 讲这个端最有价值的部分：把「你正在看什么」变成模型能看到的上下文。
