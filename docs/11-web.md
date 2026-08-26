# Web 桌面端（wem-web，Electron）

> 状态：定稿。2026-08-22 首次成文，同日重写为完整版。
> 本文档是桌面端的实施蓝图；实现与文档冲突时，要么改实现要么改文档并注明原因。

## 进程结构：Electron 三层加一个 daemon

四个进程各司其职：

**main（Node，src/main/）**：进程管理。两件事——daemon 生命周期和窗口管理。启动时探测端口：没在线就找 wem.exe 以 daemon 子命令拉起（dev 模式找 wem-rs/target/debug，打包版找 resources 目录；WEM_DAEMON_BIN 环境变量可覆盖）。自己拉起的 daemon 在应用退出时随管（它带着 --managed，本来也会自己退休，主动 kill 更快）；外部已在跑的不动（可能是 TUI 拉起的，不越权）。

token 经 IPC 给 renderer（electronFS.getDaemonToken）：renderer 是浏览器环境，拿不到磁盘文件——这正是鉴权设计的一部分（daemon.md 的威胁模型：浏览器网页进不来，本机应用经 main 这一层有资格）。

版本对比也在 main：daemon 的 git 版片和本程序编译时注入的 __WEM_GIT_VERSION__（electron.vite.config 的 define）不一致就警告——旧 daemon 没重启。

**preload（src/preload/）**：IPC 桥。只暴露最小面（读 token、少量文件操作），不开通用的 Node 通道。

**renderer（React，src/renderer/）**：全部界面。见下节。

**daemon（wem.exe daemon 子命令）**：全部业务状态。renderer 崩了、重启了，状态不丢重连接上——和 TUI 同一个权威。

## renderer 分层

三层单向依赖（组件 → store → api）：

**api/（协议客户端）**。ws.ts 是基础设施：连接管理、rpc 调用（带超时和重连）、通知订阅（onNotification）。其余按域组织（agent.ts 的会话和聊天 RPC、settings.ts 的设置 KV）。**renderer 全走 WS JSON-RPC，零 axios**——2026-08-22 settings 从 HTTP 迁到 WS 后删掉了 axios 基座，HTTP 在整个桌面端只剩 main 探活的 health 请求。

TS 类型手工对齐 Rust 协议（api/types.ts）——没有代码生成，改动靠两端同步。这是已知欠账（长期该用 ts-rs 从 Rust 类型生成，Pi 的做法），现在靠「协议变更时两端同时改」的纪律撑着。

**stores/（Zustand 全局状态）**。状态流：WS 通知 → store action 改状态 → 组件订阅 store 渲染。组件不直接发 RPC。几个主要的：

- agentStore：会话和消息流。init 有单例守卫（防重复订阅事件）、按 sessionId 过滤通知（多端视角）
- projectStore：工作空间目录（文件树的根）
- settingsStore：用户设置（WS settings.get/set 的读写）
- 布局和 tab 相关 store（面板怎么摆）

面板卸载或切 tab 状态不丢（状态在 store 不在组件）——这是当初选 Zustand 弃手写 Context 的原因（zustand_state_management 记录）。

**components/**：渲染。AgentPanel（对话：消息流、工具卡折叠、审批卡、命令补全）、settings/（模型配置表单——provider 增删改、从服务商拉取模型、上下文窗口声明）、editor/（知识库块编辑器，block 模型的 UI 侧）、layout/（面板系统）。

## 与 TUI 的关系：同协议的两个消费者

两端走同一条 WS 协议、连同一个 daemon、共享同一批会话（事件流带 chat_room_id 各自过滤）。daemon 是唯一真相，两端对等——「先开 TUI 再开桌面端」和反过来，效果一样（谁先来谁拉起 daemon，后来者直连）。

差异只在体验层：TUI 的会话接续按启动目录锚定（在哪个目录打开就是哪个项目），桌面端有工作空间的概念（能看到所有项目并点击进入——projects.list 聚合）。

**项目切换器**（WorkspaceBar 左上角）：shadcn Popover——最近项目列表（项目名 + 全路径 + 房间数 + 活跃时间，当前高亮）、底部「打开其他项目…」走系统目录框。切换经 agentStore.switchProject：setDir + 按新目录过滤会话 + 接续该项目最近会话（无则新建绑定）。会话列表头部同带过滤状态与「显示全部项目」切换（对齐 TUI 浮层的 scope 语义）。

命令表目前两份维护（TUI 的 commands.rs 和 AgentPanel 的 COMMANDS，有互指注释防漂移）。长期解法是协议下发（daemon 告诉客户端有哪些命令），记录在待办。

## 待办

- **命令表协议下发**（消除双份，两端的命令集自动一致）
- **文件树轮询 → 推送**：现在是轮询 readdir，规划 daemon 侧文件监视经 WS 推送变更（pi 笔记的 workspace 事件流思路）
- **TS 类型生成**：从 Rust 协议类型生成 TS（ts-rs），消除手工对齐
