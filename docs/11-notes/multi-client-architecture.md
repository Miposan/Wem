# 多端客户端架构调研 —— Codex / Claude Code / DeepSeek Harness / Wem

> 状态：笔记。调研时间 2026-08-19；事实全部来自本地源码（`temp/` 下的 codex、claude_code_annotated-main、deepseek-harness），涉及闭源部分的推断单独标注。
> 读完这篇你能回答：**三家既有终端又有桌面端的 agent 产品，是不是都共用同一套 agent 处理流程？它们的界面和内核是怎么连接起来的？后台服务的生命周期怎么管、会不会留下「前端都关了、后台还活着」的孤儿进程？Wem 为什么走常驻 daemon 这条路，又为此付出了什么代价？**
> 这篇是设计时的调研记录，不是教程。要按顺序读产品本身，从 [README](../README.md) 的「从头读一遍」进。

## 这篇调查为什么做

Wem 的架构是「常驻 wem-daemon + 多端客户端」——一个一直开着的内核，终端、网页、VSCode 三个界面连上去用它。这套做法在当时不算主流，所以对照三家同样既有终端界面又有桌面端的产品（Codex、Claude Code、DeepSeek Harness，简称 dsh）做了一次源码级调查，想回答两个问题：

1. 它们是否共用同一套 agent 处理流程（循环、工具执行、上下文管理）？如果是，代码是怎么组织的？
2. 后台服务的生命周期怎么管理？会不会产生「前端都关了、后台还活着」的孤儿进程？

下面按「先总览、再逐个看、最后收回来看 Wem」的顺序写。这一节的结论有两个地方被 Wem 后续的设计直接引用了：孤儿进程那段（第五节的 LSP 式退休机制）落在 [08-daemon/01-daemon.md](../08-daemon/01-daemon.md)，组织方式那段（第六节）落在多端架构本身。

## 一、总览

四家**全部共用同一套 agent 处理流程，UI 全是壳**——也就是说，界面那层自己不实现循环和工具执行，只负责显示和交互。真正的差别在「壳和内核怎么连接」：

| | agent 流程 | 壳与内核的连接 | 同时开 TUI + 桌面端 | 无消费者自动退休 |
|---|---|---|---|---|
| Codex | codex-core 一套 | 跨进程，JSON-RPC（app-server） | 两套内核并存，实时不互通 | 无（daemon 永活，显式管理） |
| Claude Code | QueryEngine 一套 | 进程内直调；跨设备走消息协议 | 本地不并存（桌面端在云端） | 无（不适用） |
| dsh | base 插件层一套 | 同进程，强制走 API 网关 | 浏览器连同一个前台进程 | 无（前台进程，Ctrl+C 即退） |
| Wem | wem-core 一套 | 跨进程，WS JSON-RPC（wem-daemon） | 连同一个 daemon，实时互通 | 待做（LSP 式退休） |

这张表最后两列就是本文的重点：前三家都不用管「没客户端了要不要退」这件事，因为它们的架构里根本不会出现孤儿内核；只有 Wem 把它当成必须自己解决的问题。

## 二、Codex：内核打成服务，所有端做客户端

Codex 的做法是**把内核做成一个独立的服务，所有界面都当客户端**。这是跟 Wem 最像的一家，所以看得最细。

### 分层

- codex-core：agent 循环、工具、上下文，唯一一套
- app-server：core 的 JSON-RPC 协议外壳（app-server/Cargo.toml:43 直接依赖 codex-core）
- 客户端：终端 TUI、桌面端、IDE 扩展，全部经 app-server 协议消费。TUI 的依赖清单里没有 codex-core——UI 层碰不到 agent 实现，只能走协议

最后这一点值得单独说一句：它是靠**依赖清单**来保证「界面层不许直接调内核」的，也就是说这是纪律，不是编译器强制的边界（Wem 那边用独立的 crate 把这条变成了更硬的约束，见第六节）。

### 进程拓扑（tui/src/lib.rs:264-268, 865-873）

TUI 启动时按顺序选择目标，选到哪个用哪个：

1. 命令行给了远程地址 → 连远程 app-server（WebSocket）
2. 本机 daemon socket 存在且能连 → 连 daemon（LocalDaemon）
3. 都没有 → Embedded：app-server 作为库内嵌进 TUI 进程，单进程跑完（默认）

Windows 上探测函数恒返回 None（tui/src/lib.rs:444），即 Windows 的 TUI 永远走 Embedded 这条路。

### daemon（app-server-daemon crate，experimental）

- 拉起方式 detached（backend/pid.rs:185-191），脱离任何父进程
- 退出只有显式 stop 命令一条路（SIGTERM，超时升级 SIGKILL，pid.rs:520-535）
- 无任何「客户端断开就退出」的逻辑；带无限循环的自动更新器（update_loop.rs），设计上打算常驻
- 用途：远程控制、多设备共享场景的可选组件，未成为默认能力

### 同时开 TUI + 桌面端会怎样

- 桌面端 spawn 自己的 app-server 子进程（stdio 一对一；桌面端闭源，此为公开架构描述）
- TUI 探测不到桌面端的 stdio app-server（它不创建 daemon socket）→ 自己再内嵌一个内核
- 结果：机器上两套完整 agent 引擎并存，互不知道对方
- 数据层面共享：会话存 codex_home/sessions/（rollout/src/lib.rs:25），配置同一份——一端跑完的会话另一端重新打开能看到（冷共享）；实时流式输出互不可见
- 同一工作目录两边都能改文件，无协调

这就是上表里「两套内核并存，实时不互通」的来由：共享是**冷共享**——存下来的东西能看见，正在发生的事看不见。

### 取舍

用「各起各的内核」换架构简单：默认形态不产生孤儿进程，实时共享的需求交给云端或实验性 daemon。适合云端优先的产品战略（OpenAI 的跨设备方案在云端）。

## 三、Claude Code：一个二进制多种入口，引擎进程内共享

### 分层

- QueryEngine（agent 引擎）：进程内库，唯一一套
- 入口（src/entrypoints/）：cli.tsx（TUI）、sdk/（无头模式）、mcp.ts（把 agent 包成 MCP server）、bridge/（被远程反控）

四种入口都在同一个包里直调同一套引擎，没有跨进程边界——它们是同一个进程里的库调用，而不是通过协议来回传消息。

### 桌面端 / 手机端（claude.ai 的 Code 界面）怎么工作

UI 不在本地，走两条路（bridge/bridgeEnabled.ts、server/directConnectManager.ts）：

- 云端沙箱：会话整个跑在云端 VM，本地无进程。云端跑的就是同一份 agent 代码的 SDK 模式
- Remote Control：本地跑一个 claude 进程，它向 Anthropic 云中继发起出站 WebSocket，被网页/手机反向控制。本地进程的生命周期由用户手动管理，会话过期需手动重启（bridge/bridgeApi.ts:474）

### 取舍

跨端共享靠消息协议和云端，不靠本地共享进程。本地永远只有「一个被控客户端进程」，孤儿问题不存在。适合订阅制云服务形态；代价是本地多端实时共享做不到。

## 四、DeepSeek Harness（dsh）：agent 核心是插件，不同配方组合出不同形态

### 分层（dsh 仓库 docs/architecture.md，非本文档集）

- dsh-base：所有形态共用的 agent 核心（模型适配、工具、持久化、沙箱、审批）
- dsh-web-app：往上叠浏览器界面 → dsh web（一个前台进程：内核 + HTTP 服务 + 网页，浏览器是客户端）
- dsh-headless：往上叠一次性执行器 → dsh headless（跑完就退，无 server）

profile（配方）+ bundle（分发单元）的组合机制是它的核心设计：每个部分都是插件，包括 agent 循环本身。也就是说，连「循环怎么跑」都能被换掉、重新拼装。

### 边界

壳与内核同进程，但浏览器只能经 host 包的 API 网关（apiproxy）消费——插件边界强制了分层。跟 Codex 靠依赖清单自律不同，这里是插件机制从结构上挡住了越界。

### 生命周期

dsh web 是用户看着的前台进程，Ctrl+C 触发优雅退出（apps/cli/src/process-shutdown.ts：信号 → 最多 5 秒宽限清理 → 强制退出）。没有独立后台，也就没有孤儿。

### 取舍

单进程前台模型最简单，浏览器天然多客户端（多标签页共享同一前台进程）。但没有常驻能力：关终端一切结束，后台长任务不能脱离 UI 存活。

## 五、孤儿进程问题：三种回避方式与一个正解

三家都没有「无消费者自动退休」机制，原因很简单——它们的默认架构根本不产生孤儿：

| 方式 | 代表 | 原理 |
|---|---|---|
| 内嵌 | Codex TUI 默认 | 内核长在客户端肚子里，客户端死内核死 |
| 附属进程 | Codex 桌面端 | 内核是客户端的子进程（stdio），父死子亡 |
| 前台进程 | dsh | 用户自己看着的进程，Ctrl+C 即退 |
| 云端 | Claude Code | 内核在云端，本地无后台 |

Wem 把常驻 daemon 当主路径（终端 + 桌面端实时共享同一批本地会话），必然会面对「前端都关了、后台还在」的时刻，回避不了，需要正面的退休机制。这一节是整篇调查对 Wem 最有用的部分，[08-daemon/01-daemon.md](../08-daemon/01-daemon.md) 讲 daemon 生命周期时直接引用了这里。

成熟的对应方案是语言服务器（LSP）模式——rust-analyzer、gopls、VS Code 的 TS server 全都这么做，十几年验证：

- daemon 自己数活跃连接（WS 长连接），不依赖客户端退出时通知——客户端崩溃、被杀、断电，连接断开在操作系统层面必然可感知，全覆盖
- 连接归零不立即退：等宽限期（抗 TUI 重启间隙、桌面端热重载的抖动）
- 有进行中的回复不算空闲（后台任务先干完）

Wem 已落地此机制（宽限 10 秒，wem-daemon/src/server.rs 的 retirement_watchdog）：WS 连接注册表兼作客户端计数，**判定只看连接数**——正在跑的任务/子 agent 不阻止退休（客户端全关即无人消费结果），axum graceful shutdown 收尾。无 managed/手动启动例外——daemon 一律退休，不脱离客户端独立存在（2026-10-02 拍板，含「任务不阻止退休」的二次修正）。

注意最后那条修正：最初的方案里「有进行中的回复不算空闲」（也就是任务在跑就不退），后来改成了「只看连接数」——因为客户端全关了就没人来消费结果，留着它只会变成孤儿。

## 六、Wem 的位置与结论

- 组织方式与 Codex 同构：wem-core 对应 codex-core，wem-daemon 对应 app-server，「客户端只依赖 wem-protocol、不碰内核实现」用独立 crate 强制（比 Codex 的自觉依赖更硬）
- 出厂形态：单二进制 wem——默认终端客户端，`wem daemon` 子命令进服务模式（对齐 Codex 一个 codex 二进制多子命令；任务管理器里两个进程同名是接受的代价，Codex 在 Windows 同样如此）。TUI 拉起后台 = spawn 自己，编译产物与分发都只有一份
- 比 Codex 激进的一处：共享 daemon 是默认形态而非实验可选件。这是需求的直接后果——一人多端工作台，终端和桌面端要实时看同一个会话（WS 事件推送解耦已落地：断线重连即接上流、多端一致）
- 该架构已付掉的代价：token 鉴权、版本协商、事件推送解耦、自动拉起（wem-tui/src/process.rs：探活失败 spawn 同目录 wem-daemon）
- 孤儿进程：已解决（LSP 式退休，见上节）；开发期两步编译：README 合并命令缓解；常驻内存：几十 MB 级，可接受

一句话总结取舍：Codex 用「各起各的内核」换简单，把实时共享留给云端；Wem 把共享做成默认，孤儿问题自己兜底。对云端优先的产品，前者对；对本地优先的一人多端工作台，后者对。

---

**这一组笔记的清单**见 [docs/README.md](../README.md) 的「10 路线图 / 11 笔记」一节。**下一篇** [pi-agent.md](pi-agent.md) 是对另一个参考项目 Pi 的调研笔记：它的循环怎么组织、压缩怎么做、模块怎么切。
