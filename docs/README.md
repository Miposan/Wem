# Wem 文档

> 这份文档说明 **Wem 是什么、由哪些部分组成、各部分为什么这么设计**。

## Wem 是什么

Wem 是一个**跑在你自己机器上的 AI 工作台**。你在终端里、在浏览器里、在 VSCode 里跟它说话，它帮你读写代码、执行命令、查资料，同时把每一次对话、每一份知识都记下来。

它有一个**常驻内核**（叫 daemon），所有真正的工作都在它里面做：跟模型对话、执行工具、保存会话、管理知识库。你会直接接触的是**三个界面**——终端界面（wem-tui）、网页桌面端（wem-web）、VSCode 插件端。三个界面连的是**同一个内核**，看到的是**同一份会话**：你在终端里发一条消息，网页上也能看到。

```mermaid
flowchart TB
    tui["终端界面<br/>wem-tui"]
    web["网页桌面端<br/>wem-web"]
    vsc["VSCode 插件<br/>wem-vscode"]
    daemon["内核 daemon<br/>会话 / 模型接入 / 工具 / 知识库<br/>常驻进程 · 唯一的状态权威"]
    tui -- "同一条 WebSocket" --> daemon
    web --> daemon
    vsc --> daemon
```

## 这套文档怎么组织

文档按**阅读递进方向**排：先建立边界和对象，再看执行、上下文与落盘，最后进入工具、服务和客户端。它是阅读顺序，不严格等同于代码依赖图。

最早的几组是地基：**协议**是两边的类型契约，**模型接入**是「怎么跟模型说话」，**会话**是对话的所有权边界，**agent 内核**执行这段对话，**上下文管理**决定每一步发给模型什么，**存储层**说明事实落在哪里。

```mermaid
flowchart TB
    o["01 总览<br/>先知道 Wem 是什么、长什么样"] --> p["02 协议<br/>两边的契约：装什么、怎么说话"]
    p --> prov["03 模型接入<br/>怎么问模型：三家方言 → 一种事件"]
    prov --> sess["04 会话<br/>对话的所有权与生命周期"]
    sess --> runtime["05 agent 内核<br/>一轮对话怎么执行"]
    runtime --> ctx["06 上下文管理<br/>这一步发给模型什么"]
    ctx --> store["07 存储层<br/>事实怎么落盘"]
    store --> core
    subgraph core["内核（core）"]
        direction LR
        t["08 工具系统"]
        sa["09 子 Agent"]
        kn["10 知识库"]
    end
    core --> d["11 daemon<br/>把内核立成一个常驻服务"]
    d --> c["12 客户端<br/>TUI / 网页 / VSCode 三个界面"]
    c --> r["13 路线图<br/>还要做什么"]
    c --> n["14 调查笔记<br/>设计时的调研与权衡记录"]
```

## 从头读一遍

想把整个系统串起来，按这个顺序读就够了：**01 → 02 → 03 → 04 → 05 → 06 → 07 → 08 → 09 → 11 → 12**。

- 01 讲清「是什么、形状如何」，以及 agent 这套框架由哪几块组成；
- 02 讲「契约里有什么、三端怎么跟内核说话」；
- 03 讲怎么问模型：三家协议各自长什么样，以及我们怎么把它们收成一种事件；
- 04 讲会话对象和历史边界；
- 05 讲内核的核心：一轮对话怎么跑，以及它周边的失败路径和行为框架；
- 06 讲上下文怎么组装、压缩和计量；
- 07 讲消息历史和落盘恢复；
- 08 讲 Agent 能调用什么，App 与 operation 怎么组织；
- 09 讲子 Agent 怎么出生、休眠、唤醒、通信和恢复；
- 11 讲内核怎么变成服务；
- 12 讲三个界面各自怎么工作。

想看得更细（工具、子 Agent、知识库、存储表结构），再进 08、09、10 和 07。

## 全部文档

### 01 总览

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [01-overview/01-overview.md](01-overview/01-overview.md) | Wem 的定位、整体形状、为什么分出这几个部分、多设备方向与当前进度 | 定稿 |
| [01-overview/02-agent-framework.md](01-overview/02-agent-framework.md) | agent 的框架：会话、执行体、循环各管什么，一轮对话怎么走完，四样外部能力与状态边界 | 定稿 |

### 02 协议

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [02-protocol/01-protocol.md](02-protocol/01-protocol.md) | 协议层：装什么、RPC 编解码与版本、模块清单 | 定稿 |
| [02-protocol/02-api-reference.md](02-protocol/02-api-reference.md) | API 参考：客户端怎么连内核、每个方法传什么拿什么、内核主动推什么（面向要写客户端的人） | 定稿 |
| [02-protocol/03-codegen.md](02-protocol/03-codegen.md) | 跨语言类型生成：Rust 生成 TypeScript 类型与 RPC 常量 | 已实施 |

### 03 模型接入

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [03-provider/01-wire-protocols.md](03-provider/01-wire-protocols.md) | 三大协议：Chat Completions / Responses / Messages 各自长什么样，放一起看时的四处分歧 | 定稿 |
| [03-provider/02-provider.md](03-provider/02-provider.md) | 模型接入层使用指南：端点配置、RPC、Turn 级配置快照、模型路由、生成调用与错误归属 | 定稿 |
| [03-provider/03-protocol-gaps.md](03-provider/03-protocol-gaps.md) | 三项补齐设计：思考字段探测、用量缓存分账、缓存路由 key | 设计稿 |

### 04 会话

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [04-session/01-session-design-research.md](04-session/01-session-design-research.md) | 其他 coding agent 的 session 与 agent 对象设计：Codex、Claude Code、zcode、Pi 的档案、运行现场、投影、会话树与子 agent 对比 | 调研 |
| [04-session/02-session-model.md](04-session/02-session-model.md) | Session 的对象模型、设计理由、消息流、持久化恢复、生命周期，以及主/子 Agent 与任务投影的单一状态来源 | 定稿 |
| [04-session/03-agent-message-log.md](04-session/03-agent-message-log.md) | 对话历史（AgentMessageLog）：统一 Message、开放发送者、时间戳、历史操作、派生索引与恢复规则 | 已实施 |
| [04-session/04-rewind.md](04-session/04-rewind.md) | 对话回退：物理日志、有效历史、统一回退点、文件快照绑定、任务边界与客户端接口 | 已实施 |

### 05 agent 内核

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [05-agent-runtime/01-architecture.md](05-agent-runtime/01-architecture.md) | 内核架构：核心类型怎么分、一轮对话的完整流程、取消、工具批次、消息入口与 fork | 已实施 |
| [05-agent-runtime/02-resilience.md](05-agent-runtime/02-resilience.md) | 出错时的兜底：超窗、断流、崩溃、取消盲区 | 定稿（已实施） |
| [05-agent-runtime/03-behavior.md](05-agent-runtime/03-behavior.md) | 行为框架：准则、验证闭环、项目说明书、提问工具、请求前缀 | 定稿（已实施） |
| [05-agent-runtime/04-pending-messages.md](05-agent-runtime/04-pending-messages.md) | 待投递的消息：忙时输入的一条队列、两档投递时机、记账与崩溃恢复 | 已实施 |

### 06 上下文管理

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [06-context-management/01-context-manager.md](06-context-management/01-context-manager.md) | 上下文管理：MessageView、按顺序排列 Environment/Message 的 ModelContext、Step 组装管线、ContextSnapshot，以及压缩和计量 | 已实施 |
| [06-context-management/02-message-model.md](06-context-management/02-message-model.md) | 统一 Message、开放发送者、消息分类、时间戳、历史操作与 Provider 投影 | 已实施 |
| [06-context-management/03-context-curation/01-research.md](06-context-management/03-context-curation/01-research.md) | 上下文裁剪研究：历史选择式压缩、JEV 判断、尾部增长控制、缓存成本与实验设计 | 调研 |

### 07 存储层

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [07-storage/01-session-storage.md](07-storage/01-session-storage.md) | 会话存储：事件表、列表索引、成员与任务登记、外部 artifact、删除范围和崩溃恢复 | 已实施 |

### 08 工具系统

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [08-agent-tools/01-architecture.md](08-agent-tools/01-architecture.md) | 工具系统总览：App 与 operation、AppView 查询、ToolSpec、AgentToolSet、执行链、TaskRegistry 和来源安装 | 已实施 |
| [08-agent-tools/02-code-editing.md](08-agent-tools/02-code-editing.md) | 代码编辑策略：改动怎么做才算稳 | 定稿 |
| [08-agent-tools/03-sandbox.md](08-agent-tools/03-sandbox.md) | 沙箱设计（独立立项，不在当前批次） | 草案 |
| [08-agent-tools/04-tools-and-permissions.md](08-agent-tools/04-tools-and-permissions.md) | 权限规则、判定顺序、危险路径与命令、审批和 Hook 的实际接入范围 | 已实施（PreToolUse Ask 与正常用户输入的 UserPromptSubmit 未接通） |
| [08-agent-tools/05-edit-trust.md](08-agent-tools/05-edit-trust.md) | 编辑信任：改动前的守卫、可撤销的快照、改动后的审查 | 守卫与撤销已实施 |
| [08-agent-tools/06-tool-plugins.md](08-agent-tools/06-tool-plugins.md) | App 协议与工具扩展：语义端口、AppRegistry、AppHost、Shell 后端、MCP 与外部 App 后续 | 已实施 |
| [08-agent-tools/07-plugin-system.md](08-agent-tools/07-plugin-system.md) | 插件系统基础方案：三层插件、Rust PluginHost、进程级 App、TS UiPlugin、类型化 Slot、组合与实施边界 | 实施蓝图 |

### 09 子 Agent

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [09-sub-agents/01-sub-agents.md](09-sub-agents/01-sub-agents.md) | 子 Agent：对象拆分、生命周期、spawn 与 fork、单向通信、独立事件流、观察停止与恢复 | 已实施 |

### 10 知识库

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [10-knowledge/01-block-model.md](10-knowledge/01-block-model.md) | 块模型：邻接树、容器块与叶子块、类型参数、容器规则、标题大纲、字段、位置键 | 设计稿 |
| [10-knowledge/02-storage.md](10-knowledge/02-storage.md) | 存储：权威表与派生表、索引与外键、schema 版本与迁移、思源反面参照 | 设计稿 |
| [10-knowledge/03-editing.md](10-knowledge/03-editing.md) | 编辑管道：四个原子操作、容器校验、事务执行、内核撤销、事务级广播 | 设计稿 |
| [10-knowledge/04-refs-and-search.md](10-knowledge/04-refs-and-search.md) | 引用与搜索：引用语法与解析、反链与失效、FTS 现状与分词升级、属性查询 | 设计稿 |
| [10-knowledge/05-assets-and-history.md](10-knowledge/05-assets-and-history.md) | 资源与历史：内容寻址、上传与清理、文档级快照与恢复 | 设计稿 |
| [10-knowledge/06-markdown.md](10-knowledge/06-markdown.md) | Markdown 互操作：导出映射、导入规则、单一解析器、边界上丢什么 | 设计稿 |
| [10-knowledge/07-ai-channel.md](10-knowledge/07-ai-channel.md) | AI 协同写作通道：共视共改、文档投影、锚点操作、子树替换、编辑器接入 | 设计稿 |
| [10-knowledge/08-roadmap.md](10-knowledge/08-roadmap.md) | 路线图：四期范围与验收、与思源功能面对照、实施依赖顺序 | 设计稿 |

### 11 daemon

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [11-daemon/01-daemon.md](11-daemon/01-daemon.md) | daemon 服务形态：进程模型、生命周期（退休）、访问边界、接口面 | 定稿 |
| [11-daemon/02-realtime-push.md](11-daemon/02-realtime-push.md) | 实时推送：Session/Agent 显式订阅、原子快照、序号与连接 writer | 已实施 |
| [11-daemon/03-config.md](11-daemon/03-config.md) | 配置：wem.json 在哪、长什么样、两条改法（编辑文件 / 配置界面）、怎么生效（热重载两阶段） | 定稿 |

### 12 客户端

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [12-clients/01-总览.md](12-clients/01-总览.md) | 三端总览：共同的地方、不同的地方 | 定稿 |
| [12-clients/02-web.md](12-clients/02-web.md) | 网页桌面端（wem-web，Electron） | 定稿 |

**终端界面（wem-tui）**，一组八篇：

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [12-clients/tui/01-architecture.md](12-clients/tui/01-architecture.md) | 一次按键的旅程：三层各管什么、怎么跟 daemon 打交道 | 定稿 |
| [12-clients/tui/02-event-loop.md](12-clients/tui/02-event-loop.md) | 事件循环：三个来源的事件怎么汇到一起、定时器与重画条件 | 定稿 |
| [12-clients/tui/03-render-pipeline.md](12-clients/tui/03-render-pipeline.md) | 渲染管线：一条消息怎么变成屏幕上的几行字 | 定稿 |
| [12-clients/tui/04-performance.md](12-clients/tui/04-performance.md) | 性能：两个卡顿的故事与实测对照 | 定稿 |
| [12-clients/tui/05-interaction.md](12-clients/tui/05-interaction.md) | 交互：一个按键该由谁来管，焦点、浮层、排队、提问 | 定稿 |
| [12-clients/tui/06-visuals.md](12-clients/tui/06-visuals.md) | 视觉：符号、状态词、颜色为什么各自只有一个定义处 | 定稿 |
| [12-clients/tui/07-units-and-views.md](12-clients/tui/07-units-and-views.md) | 执行单元与观察视图：谁在跑、跑到哪 | 定稿 |
| [12-clients/tui/08-sessions-and-state.md](12-clients/tui/08-sessions-and-state.md) | 会话、本地状态与其它视图：会话恢复、上下文 Environment/Messages 两页观察和其他浮层 | 已实施 |

**VSCode 插件端（wem-vscode）**，一组四篇：

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [12-clients/vscode/01-architecture.md](12-clients/vscode/01-architecture.md) | 为什么要做这一端、进程与连接、daemon 生命周期托管 | 设计定稿 |
| [12-clients/vscode/02-ui-interaction.md](12-clients/vscode/02-ui-interaction.md) | 界面与交互：聊天栈怎么复用、审批、状态栏 | 设计定稿 |
| [12-clients/vscode/03-editor-integration.md](12-clients/vscode/03-editor-integration.md) | 编辑器集成：上下文采集与两条去向、选区动作 | 设计定稿 |
| [12-clients/vscode/04-engineering.md](12-clients/vscode/04-engineering.md) | 工程：目录、构建打包、版本协商、开发流程与分期 | 设计定稿 |


### 13 路线图

| 文档 | 讲什么 | 状态 |
|---|---|---|
| [13-roadmap/01-总览.md](13-roadmap/01-总览.md) | 三批（可用 / 好用 / 生态与安全）的划分，以及跨设备这条线 | — |
| [13-roadmap/02-available.md](13-roadmap/02-available.md) | 第一批「可用」 | 已完成 |
| [13-roadmap/03-usable.md](13-roadmap/03-usable.md) | 第二批「好用」 | 已完成 |
| [13-roadmap/04-ecosystem-security.md](13-roadmap/04-ecosystem-security.md) | 第三批「生态与安全」 | 大部分已实施 |

### 14 调查笔记

| 文档 | 讲什么 |
|---|---|
| [14-notes/reference-agent-loops.md](14-notes/reference-agent-loops.md) | agent 循环的参照设计：Codex / Claude Code / dsh 三家源码走读 |
| [14-notes/reference-tool-systems.md](14-notes/reference-tool-systems.md) | 工具系统的参照调研：别家怎么做工具 |
| [14-notes/reference-context-compaction.md](14-notes/reference-context-compaction.md) | 上下文的压缩与计量：Codex / Claude Code / dsh / Pi 四家怎么做 |
| [14-notes/multi-client-architecture.md](14-notes/multi-client-architecture.md) | 多客户端架构的调研笔记 |
| [14-notes/pi-agent.md](14-notes/pi-agent.md) | 对 Pi 这个参考项目的调研笔记 |
| [14-notes/zcode-session-model.md](14-notes/zcode-session-model.md) | zcode 的会话模型分析：三个对象、SQLite 表结构、输入账本、快照加增量的客户端协议 |
| [14-notes/tui-audit-2026-10-03.md](14-notes/tui-audit-2026-10-03.md) | TUI 专项审查：对照 Claude Code / Codex 的交互基准与七维代码审查 |
| [14-notes/tui-visual-refinement.md](14-notes/tui-visual-refinement.md) | TUI 视觉与信息架构打磨的设计记录 |
| [14-notes/audit-2026-09-25.md](14-notes/audit-2026-09-25.md) | 一次整体审计的记录 |

## 写这些文档的约定

这套文档按 [写作原则.md](写作原则.md) 维护；每篇的状态（定稿 / 实施蓝图 / 草案 / 设计稿 / 已实施）记在上面各组的表里，正文不再自带状态行。实现和文档不一致时，要么改实现、要么改文档并说明原因。
