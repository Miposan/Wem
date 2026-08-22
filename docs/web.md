# Web 桌面端（wem-web，Electron）

> 状态：定稿。2026-08-22 首次成文。
> 本文档是桌面端的实施蓝图；实现与文档冲突时，要么改实现要么改文档并注明原因。

## 进程结构

Electron 三层：main（Node，进程管理）、preload（IPC 桥）、renderer（React）。main 负责 daemon 生命周期——启动时探测端口，没在线就找 wem.exe（dev 模式找 wem-rs/target/debug，打包版找 resources 目录）以 daemon 子命令拉起；自己拉起的（--managed）在窗口全关时随程序退出，外部已在跑的不动。token 经 IPC 从磁盘读给 renderer——浏览器网页拿不到磁盘文件，这是鉴权设计的一部分（见 daemon.md）。

版本对比在 main 做：daemon 的 git 版本和本程序编译时注入的版本（__WEM_GIT_VERSION__）不一致就警告（旧 daemon 没重启）。

## renderer 分层

- api/：协议客户端。ws.ts 是基础设施（连接管理、rpc、断线重连、通知订阅），其余文件（agent.ts / settings.ts）按域组织 RPC 调用。renderer 全走 WS JSON-RPC，零 axios（HTTP settings 端点退役后删掉了 axios 基座）
- stores/：Zustand 全局状态。agentStore（会话与消息流，订阅 agent.event 通知驱动）、projectStore（工作空间）、settingsStore、布局和 tab 相关 store。面板卸载状态不丢
- components/：渲染层。AgentPanel 对话、settings/ 设置表单、editor/ 知识库编辑器（block 模型）、layout/ 面板系统

状态流：WS 通知 → store action → 组件订阅 store。组件不直接发 RPC，全部经 store。

## 与 TUI 的关系

两端走同一条协议（wem-protocol 是共享契约的 Rust 侧，TS 类型手工对齐），连同一个 daemon，共享同一批会话（事件流带 room_id，各端按观察的房间过滤）。命令表目前两份各自维护（TUI 的 commands.rs 和 AgentPanel 的 COMMANDS，有互指注释），长期应协议下发。

## 待办

- 命令表协议下发（消除双份）
- 工作空间选择入口（projectStore.setDir 存在但无 UI 调用——功能缺口，不是死代码）
- 文件树是轮询 readdir，规划走 daemon 的文件监视推送（见 pi 笔记第 6 节的 workspace 事件流）
