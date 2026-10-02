# Wem 文档

> 这份文档说明 **Wem 是什么、由哪些部分组成、各部分为什么这么设计**。
> 每篇开头都会用一句话说明「读完这篇你能回答什么问题」，篇末会指向下一篇。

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
 01 总览 + 接口        先知道 Wem 是什么、客户端怎么跟内核说话
      │
 02 协议              两边的契约：方法、事件、消息长什么样
      │
 ┌────┴──── 内核（core）─────────────────────────┐
 03 会话模型  04 agent 循环  05 工具系统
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
- 02 讲「三端怎么跟内核对话」；
- 03、04 讲内核的核心（对话怎么存、一轮对话怎么跑）；
- 08 讲内核怎么变成服务；
- 09 讲三个界面各自怎么工作。

想看得更细（工具、模型接入、知识库、失败兜底），再进 05、06、07 和 04 的后几篇。

## 全部文档

### 01 总览

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [01-overview/01-overview.md](01-overview/01-overview.md) | Wem 的定位、整体形状、为什么分出这几个部分 | 定稿 |
| [01-overview/02-interfaces.md](01-overview/02-interfaces.md) | 接口契约：客户端怎么连内核、每个方法干什么、内核会主动推什么（面向要写客户端的人） | 定稿 |

### 02 协议

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [02-protocol/01-protocol.md](02-protocol/01-protocol.md) | 协议层 wem-protocol：方法命名空间、事件、各方法参数与返回的权威定义 | 定稿 |

### 03 会话模型

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [03-session/01-session-model.md](03-session/01-session-model.md) | 一段对话怎么存、群聊式的参与者结构、「事件流是唯一真相」怎么落地、会话的生命周期 | 定稿 |

### 04 agent 内核

先读 [04-agent-loop/README.md](04-agent-loop/README.md)（这组的入口，含阅读顺序）。八篇按编号读。

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [04-agent-loop/01-reference-loops.md](04-agent-loop/01-reference-loops.md) | 参照设计：Codex / Claude Code / dsh 三家的循环走读与对比（源码级调查） | 调查稿 |
| [04-agent-loop/02-architecture.md](04-agent-loop/02-architecture.md) | 内核架构：核心类型怎么分、一轮对话的完整流程、取消、工具批次、排队与派发 | 实施蓝图 |
| [04-agent-loop/03-context-manager.md](04-agent-loop/03-context-manager.md) | 上下文管理器：组装 / 校验 / 压缩 / 计量四件事合一个 | 定稿 |
| [04-agent-loop/04-persistence.md](04-agent-loop/04-persistence.md) | 持久化：事件溯源、事件怎么变成消息 | 定稿 |
| [04-agent-loop/05-background-execution.md](04-agent-loop/05-background-execution.md) | 后台执行：子 agent 和后台命令怎么生、怎么管、怎么把结果收回 | 已实施 |
| [04-agent-loop/06-resilience.md](04-agent-loop/06-resilience.md) | 出错时的兜底：超窗、断流、崩溃、取消盲区 | 定稿（已实施） |
| [04-agent-loop/07-behavior.md](04-agent-loop/07-behavior.md) | 行为框架：怎么给 agent 立规矩、怎么让它先问再动手 | 定稿（已实施） |
| [04-agent-loop/08-edit-trust.md](04-agent-loop/08-edit-trust.md) | 编辑信任：改动前的守卫、可撤销的快照、改动后的审查 | 守卫已实施 |

### 05 工具系统

先读 [05-agent-tools/README.md](05-agent-tools/README.md)（这组的入口）。

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [05-agent-tools/01-reference-tool-systems.md](05-agent-tools/01-reference-tool-systems.md) | 工具系统的参照调研：别人怎么做工具 | 调查稿 |
| [05-agent-tools/02-architecture.md](05-agent-tools/02-architecture.md) | 工具系统架构：工具的注册、调度、结果回流 | 已实施 |
| [05-agent-tools/03-sandbox.md](05-agent-tools/03-sandbox.md) | 沙箱设计（独立立项，不在当前批次） | 草案 |
| [05-agent-tools/04-code-editing.md](05-agent-tools/04-code-editing.md) | 代码编辑策略：改动怎么做 | 定稿 |
| [05-agent-tools/05-tools-and-permissions.md](05-agent-tools/05-tools-and-permissions.md) | 工具清单、权限判定链、干预面（hook、审批） | 实施蓝图 |

### 06 模型接入

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [06-provider/01-provider.md](06-provider/01-provider.md) | 模型接入层：三种协议客户端、配置怎么变成实例、模型怎么发现 | 定稿 |

### 07 知识库

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [07-knowledge/01-knowledge.md](07-knowledge/01-knowledge.md) | 知识库：块怎么存（平铺 + 派生树）、排序、SQLite 权威 + 可选 CRDT 同步 | 定稿 |

### 08 daemon

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [08-daemon/01-daemon.md](08-daemon/01-daemon.md) | daemon 服务形态：进程模型、生命周期（退休）、访问边界、接口面 | 定稿 |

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
| [11-notes/multi-client-architecture.md](11-notes/multi-client-architecture.md) | 多客户端架构的调研笔记 | 笔记 |
| [11-notes/pi-agent.md](11-notes/pi-agent.md) | 对 Pi 这个参考项目的调研笔记 | 笔记 |
| [11-notes/tui-visual-refinement.md](11-notes/tui-visual-refinement.md) | TUI 视觉与信息架构打磨的设计记录 | 笔记 |
| [11-notes/audit-2026-09-25.md](11-notes/audit-2026-09-25.md) | 一次整体审计的记录 | 笔记 |

## 写这些文档的约定

这套文档按下面的写法维护（TUI 那一组九篇是样板，可以照着看）：

- **由整体到部分。** 每篇先讲这个部分解决什么问题（从使用场景入手），再讲里面有哪些角色、各自干什么，最后才钻进细节。不先摆一屏幕术语。
- **一环扣一环。** 每篇开头用一句话说「读完你能回答什么」，篇末指向下一篇。整套连成一条线，而不是一堆并列的卡片。
- **讲「为什么」。** 每处设计都交代：原来是什么样 → 为什么这样有问题 → 改完得到什么。讲根本道理，不堆术语。
- **用日常的话，不用行话。** 把「维度、正交、派生、标脏、收敛、口径」这类词换成大白话；确实要用一个术语，第一次出现时就地解释。不确定读者会不会懂，就当作不懂来写。
- **不省略。** 把省着写的地方补成完整句子，别用大量破折号和短句凑。
- **配真实代码、图、例子。** 关键处贴真实代码片段（贴的时候标「做了简化」），用 ASCII 图讲结构，用前后对比表讲改动。代码里的名字（类型名、函数名）直接用代码里的真实名字，好跟代码对上。
- **同一个事实只在一处定义。** 别在两个地方各写一遍同一个东西，指过去就行（别处的文档用链接指过来）。
- **每篇顶部标状态。** 用一行引用标出这篇是「定稿 / 实施蓝图 / 草案 / 调查稿」以及日期，读者一眼知道该信到什么程度。实现和文档不一致时，要么改实现、要么改文档并说明原因。
