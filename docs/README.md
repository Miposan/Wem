# Wem 文档

> 这份文档说明 **Wem 是什么、由哪些部分组成、各部分为什么这么设计**。

## Wem 是什么

Wem 是一个**跑在你自己机器上的 AI 工作台**。你在终端里、在浏览器里、在 VSCode 里跟它说话，它帮你读写代码、执行命令、查资料，同时把每一次对话、每一份知识都记下来。

它有一个**常驻内核**（叫 daemon），所有真正的工作都在它里面做：跟模型对话、执行工具、保存会话、管理知识库。你会直接接触的是**三个界面**——终端界面（wem-tui）、网页桌面端（wem-web）、VSCode 插件端。三个界面连的是**同一个内核**，看到的是**同一份会话**：你在终端里发一条消息，网页上也能看到。

```
        ┌──────────────┐    ┌──────────────┐    ┌──────────────┐
        │  终端界面      │    │  网页桌面端    │    │  VSCode 插件   │
        │  (wem-tui)    │    │  (wem-web)   │    │  (wem-vscode) │
        └──────┬───────┘    └──────┬───────┘    └──────┬───────┘
               │  都连同一个内核，共享同一份会话           │
               └───────────────────┼───────────────────┘
                                   ▼
                        ┌────────────────────┐
                        │   内核 daemon       │   ← 常驻进程，唯一的状态权威
                        │   会话 / 模型 / 工具  │
                        │   / 知识库           │
                        └────────────────────┘
```

## 这套文档怎么组织

文档按**依赖方向**排——上层的部分只用到下层，从下往上读能看懂每一层站在什么之上：

```
 01 总览              先知道 Wem 是什么、长什么样
      │
 02 协议              两边的契约：装什么、怎么说话（含逐方法参考）
      │
 ┌────┴──── 内核（core）─────────────────────────┐
 03 会话模型  04 agent 内核  05 工具系统
 06 模型接入  07 知识库
      │
 08 daemon            把内核立成一个常驻服务
      │
 09 客户端            TUI / 网页 / VSCode 三个界面
      │
 10 路线图            还要做什么
 11 调查笔记          设计时的调研与权衡记录
```

## 从头读一遍

想把整个系统串起来，按这个顺序读就够了：**01 → 02 → 03 → 04 → 08 → 09**。

- 01 讲清「是什么、形状如何」；
- 02 讲「契约里有什么、三端怎么跟内核说话」；
- 03、04 讲内核的核心（对话怎么存、一轮对话怎么跑）；
- 08 讲内核怎么变成服务；
- 09 讲三个界面各自怎么工作。

想看得更细（工具、模型接入、知识库、失败兜底），再进 05、06、07 和 04 的后几篇。

## 全部文档

### 01 总览

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [01-overview/01-overview.md](01-overview/01-overview.md) | Wem 的定位、整体形状、为什么分出这几个部分、多设备方向与当前进度 | 定稿 |

### 02 协议

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [01-overview/01-protocol.md](01-overview/01-protocol.md) | 协议层：装什么、RPC 编解码与版本、模块清单 | 定稿 |
| [01-overview/02-api-reference.md](01-overview/02-api-reference.md) | API 参考：客户端怎么连内核、每个方法传什么拿什么、内核主动推什么（面向要写客户端的人） | 定稿 |
| [01-overview/03-codegen.md](01-overview/03-codegen.md) | 跨语言类型生成：让 Rust 与 TypeScript 两边只有一份定义 | 设计稿 |

### 03 会话模型

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [03-session/01-session-model.md](03-session/01-session-model.md) | 一段对话怎么存、成员结构、历史消息流是唯一真相怎么落地、会话的生命周期 | 定稿 |
| [03-session/02-persistence.md](03-session/02-persistence.md) | 会话落盘：流里装什么、什么不落盘、压缩与清空怎么留痕、怎么恢复 | 设计稿 |
| [03-session/message-model.md](03-session/message-model.md) | 两种消息（内部消息与上下文消息）、来源清单、投影规则、消息的旅程 | 设计稿 |

### 04 agent 内核

先读 [04-agent-runtime/README.md](04-agent-runtime/README.md)（这组的入口，含阅读顺序）。八篇按编号读。

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [04-agent-runtime/01-architecture.md](04-agent-runtime/01-architecture.md) | 内核架构：核心类型怎么分、一轮对话的完整流程、取消、工具批次、消息入口与 fork | 实施蓝图 |
| [04-agent-runtime/02-context-manager.md](04-agent-runtime/02-context-manager.md) | 上下文管理器：组装 / 验证 / 压缩 / 计量四件事合一个 | 定稿 |
| [04-agent-runtime/03-persistence.md](04-agent-runtime/03-persistence.md) | 持久化：内核怎么读写历史消息流（物化、写入路径、派生、装载） | 定稿 |
| [04-agent-runtime/04-background-execution.md](04-agent-runtime/04-background-execution.md) | 后台执行：子 agent 池和后台命令怎么生、怎么管、怎么把结果收回 | 已实施 |
| [04-agent-runtime/05-resilience.md](04-agent-runtime/05-resilience.md) | 出错时的兜底：超窗、断流、崩溃、取消盲区 | 定稿（已实施） |
| [04-agent-runtime/06-behavior.md](04-agent-runtime/06-behavior.md) | 行为框架：准则、验证闭环、项目说明书、提问工具、请求前缀 | 定稿（已实施） |
| [04-agent-runtime/07-edit-trust.md](04-agent-runtime/07-edit-trust.md) | 编辑信任：改动前的守卫、可撤销的快照、改动后的审查 | 守卫与撤销已实施 |
| [04-agent-runtime/08-pending-messages.md](04-agent-runtime/08-pending-messages.md) | 待投递的消息：忙时输入的一条队列、两档投递时机、记账与崩溃恢复 | 已实施 |

### 05 工具系统

先读 [05-agent-tools/README.md](05-agent-tools/README.md)（这组的入口）。

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [05-agent-tools/01-architecture.md](05-agent-tools/01-architecture.md) | 工具系统架构：全景与工具台、一次调用的四道、长任务与结果回流 | 已实施 |
| [05-agent-tools/02-sandbox.md](05-agent-tools/02-sandbox.md) | 沙箱设计（独立立项，不在当前批次） | 草案 |
| [05-agent-tools/03-code-editing.md](05-agent-tools/03-code-editing.md) | 代码编辑策略：改动怎么做 | 定稿 |
| [05-agent-tools/04-tools-and-permissions.md](05-agent-tools/04-tools-and-permissions.md) | 工具清单、权限判定链、干预面（hook、审批） | 实施蓝图 |

### 06 模型接入

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [02-provider-module/01-provider.md](02-provider-module/01-provider.md) | 模型接入层：核心契约、三种协议客户端、模块的输入契约、模型发现与路由 | 定稿 |

### 07 知识库

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [07-knowledge/01-knowledge.md](07-knowledge/01-knowledge.md) | 知识库：块怎么存（平铺 + 派生树）、排序、SQLite 权威 + 可选 CRDT 同步 | 定稿 |

### 08 daemon

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [08-daemon/01-daemon.md](08-daemon/01-daemon.md) | daemon 服务形态：进程模型、生命周期（退休）、访问边界、接口面 | 定稿 |
| [08-daemon/02-realtime-push.md](08-daemon/02-realtime-push.md) | 实时播报：事件从内核到界面的四站链路、广播范围、漏收与对齐方案 | 设计稿 |
| [08-daemon/03-config.md](08-daemon/03-config.md) | 配置：wem.json 在哪、长什么样、两条改法（编辑文件 / 配置界面）、怎么生效（热重载两阶段） | 定稿 |

### 09 客户端

先读 [09-clients/README.md](09-clients/README.md)（三端总览）。

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [09-clients/tui/README.md](09-clients/tui/README.md) | 终端界面（wem-tui），一组九篇：架构、事件循环、渲染、性能、交互、视觉、执行单元、会话 | 定稿 |
| [09-clients/02-web.md](09-clients/02-web.md) | 网页桌面端（wem-web，Electron） | 定稿 |
| [09-clients/vscode/README.md](09-clients/vscode/README.md) | VSCode 插件端（wem-vscode），一组五篇 | 设计定稿 |

### 10 路线图 / 11 笔记

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [10-roadmap/README.md](10-roadmap/README.md) | 路线图入口：三批（可用 / 好用 / 生态与安全） | — |
| [10-roadmap/01-available.md](10-roadmap/01-available.md) | 第一批「可用」 | 已完成 |
| [10-roadmap/02-usable.md](10-roadmap/02-usable.md) | 第二批「好用」 | 已完成 |
| [10-roadmap/03-ecosystem-security.md](10-roadmap/03-ecosystem-security.md) | 第三批「生态与安全」 | 大部分已实施 |
| [11-notes/reference-agent-loops.md](11-notes/reference-agent-loops.md) | agent 循环的参照设计：Codex / Claude Code / dsh 三家源码走读 | 调查稿 |
| [11-notes/reference-tool-systems.md](11-notes/reference-tool-systems.md) | 工具系统的参照调研：别家怎么做工具 | 调查稿 |
| [11-notes/multi-client-architecture.md](11-notes/multi-client-architecture.md) | 多客户端架构的调研笔记 | 笔记 |
| [11-notes/pi-agent.md](11-notes/pi-agent.md) | 对 Pi 这个参考项目的调研笔记 | 笔记 |
| [11-notes/zcode-session-model.md](11-notes/zcode-session-model.md) | zcode 的会话模型分析：三个对象、SQLite 表结构、输入账本、快照加增量的客户端协议 | 调查稿 |
| [11-notes/reference-context-compaction.md](11-notes/reference-context-compaction.md) | 上下文的压缩与计量：Codex / Claude Code / dsh / Pi 四家怎么做 | 调查稿 |
| [11-notes/tui-audit-2026-10-03.md](11-notes/tui-audit-2026-10-03.md) | TUI 专项审查：对照 Claude Code / Codex 的交互基准与七维代码审查（75 条发现与复核记录） | 笔记 |
| [11-notes/tui-visual-refinement.md](11-notes/tui-visual-refinement.md) | TUI 视觉与信息架构打磨的设计记录 | 笔记 |
| [11-notes/audit-2026-09-25.md](11-notes/audit-2026-09-25.md) | 一次整体审计的记录 | 笔记 |

## 写这些文档的约定

这套文档按 [写作原则.md](写作原则.md) 维护；每篇的状态（定稿 / 实施蓝图 / 草案 / 调查稿）记在上面各组的表里，正文不再自带状态行。实现和文档不一致时，要么改实现、要么改文档并说明原因。
