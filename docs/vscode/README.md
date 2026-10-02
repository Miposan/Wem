# VSCode 插件端（wem-vscode）

> 状态：设计定稿（2026-10-02）；v0.1 已实施（构建通过，见文末实施注记）。
> 本文是这组文档的入口：先讲这个端是什么、为什么值得做、参考了谁，然后给出文档索引与分期范围。

## 为什么有这一端

Wem 的形态是「daemon 是唯一真相，界面可以有多个」。现在有两个界面：TUI（终端流）和 Electron 桌面端（知识管理与全局对话）。两者覆盖的场景之外，还有用户一天里待得最久的那个环境——编辑器。写代码时人的注意力在 VSCode 里，agent 在旁边的终端窗口里跑，上下文（正在看的文件、选中的代码段）靠用户手动贴。VSCode 端的价值就是把这个距离消掉：聊天面板长在编辑器里，当前文件与选区天然就是上下文，agent 的改动可以直接用编辑器自己的 diff 看。

它同时解决一个已有需求。TUI 的 IDE 上下文功能（wem-tui/src/ide_context.rs）现在靠「借道 Codex 官方扩展的 IPC」实现——前提是用户装了 Codex 扩展；候选路径里本来就预留了 Wem 自己的位置（`\\.\pipe\wem-ide-ipc` / `~/.wem/ipc/wem-ide-ipc.sock`，ide_context.rs:186-203）。VSCode 端把这个 IPC 服务端供上，TUI、将来任何本地客户端立刻从「借道」变成「自家链路」，不依赖别人的扩展。

## 这个端是什么

- **第三种 daemon 客户端**。与 TUI、桌面端同一条 WS 协议、同一个会话池、同一批事件——先开谁后开谁效果一样，谁先来谁拉起 daemon。
- **编辑器里的聊天面板**：流式回复、工具卡、审批交互、会话管理，与另外两端同构。
- **编辑器上下文的提供者**：把「正在看的文件、光标、选区、打开的文件」采集上报（喂给模型的 `<ide-context>`），同时经 IPC 提供给 TUI 等本地客户端。
- **编辑器动作的入口**：右键把选区发给 agent、点击回复里的 `file:line` 跳到源码、用原生 diff 查看 agent 的改动。

## 这个端不是什么

- **不是另一个 agent**。模型调用、工具执行、会话状态全在 daemon；插件是纯客户端，进程里没有业务逻辑（与 Electron 端「main 保持薄」同一条纪律）。
- **一期不做编辑器内自动编辑**（inline diff、逐 hunk 接受/拒绝、代码补全式交互）。审查能力（hunk 接受/拒绝）属于编辑信任设计（[08-edit-trust.md](../agent-loop/08-edit-trust.md)），排在 v0.2。
- **不做第二套 UI 体系**。聊天渲染复用 wem-web 已有的 React 栈（见 [02-界面与交互.md](02-界面与交互.md) 的复用策略），不重写一套 VSCode 专用组件。

## 参考了什么

按「在别人的实物上做功」的原则，逐一列出参考对象与借鉴点：

| 参考 | 拿了什么 |
|---|---|
| [Cline](https://github.com/cline/cline)（Apache-2.0，开源 VSCode agent 插件） | webview 架构的整体形状：extension host 持逻辑 + webview 持 UI、postMessage 桥、sidebar（WebviewView）与编辑器区（WebviewPanel）双形态、单个 provider 单例管理两种视图、`retainContextWhenHidden` 保状态、平台能力经接口注入（它的 HostProvider 思路） |
| CodeWhale 的 VSCode 扩展（本仓库 temp/CodeWhale/extensions/vscode，MIT） | attach 模型的具体做法：探测（health → info 两步）、状态联合类型、StatusBar + webview 视图的组织、配置项设计（commandPath / host / port / 刷新间隔）、「在可见终端里启动 runtime」的透明模式 |
| [pi-vscode](https://github.com/pithings/pi-vscode)、VT Code | 「外部 Rust 进程 + VSCode 桥」的同构先例：`@pi` chat participant 承载流式 RPC 回复、编辑器状态桥、状态栏集成的做法 |
| Codex 官方扩展的 ide_context IPC 协议 | 直接沿用其帧协议与 JSON 形状（u32 LE 长度 + JSON、`ide-context` 方法、`workspaceRoot` 参数）——wem-tui 已实现客户端侧（ide_context.rs 即照抄它的 ipc.rs），插件做服务端侧，两边形状严丝合缝 |
| VSCode 官方 Chat Participant API（1.95+ 稳定） | 可选第二入口（`@wem` 在原生 Chat 视图里问答）——一期不做，记在 [04-工程.md](04-工程.md) 的后续项 |

直接改别人代码的边界：Cline 是 Apache-2.0，理论可改，但它的架构是「agent 在扩展进程里」，与 Wem 的 daemon 中心不同构，改造成本大于照形状自写。因此采用「参考结构、自写实现」，可复用的具体代码是 wem 自己的 wem-web 渲染栈（见下）。

## 文档索引

| # | 文档 | 内容 |
|---|---|---|
| 01 | [01-架构.md](01-架构.md) | 进程与连接：扩展宿主、webview、daemon 三者的职责与数据流；webview 桥的消息形状；daemon 生命周期托管；多窗口 |
| 02 | [02-界面与交互.md](02-界面与交互.md) | 聊天面板的复用什么、怎么复用；审批、工具卡、会话切换、状态栏、命令与快捷键 |
| 03 | [03-编辑器集成.md](03-编辑器集成.md) | IDE 上下文采集与两条去向（上报 daemon、IPC 提供给 TUI）；选区右键动作；文件引用跳转；与 diff、诊断的配合 |
| 04 | [04-工程.md](04-工程.md) | 目录结构、构建与打包、版本协商、开发流程、测试、发布路径、后续项 |

## 分期（v0.1 已实施）

- **v0.1（第二批交付）**：侧边栏聊天面板（流式、工具卡、审批、会话切换与恢复）、编辑器上下文（上报 + IPC server）、选区右键动作、文件引用跳转、daemon 生命周期托管、状态栏。做到「VSCode 里完整用起来」。
- **v0.2**：编辑器区 panel 形态、agent 改动的原生 diff 查看、hunk 审查（依赖编辑信任设计）、诊断上下文、`@wem` chat participant（可选）。
- **按需**：终端启动入口（在 VSCode 集成终端里开 TUI——本来就是另一条路，插件不必重复）。
