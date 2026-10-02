# Wem 设计文档

每篇一个域，文件名序号即推荐阅读顺序（按依赖链：契约 → 数据 → 执行 → 服务 → 客户端）。
头部带状态行（定稿/草案 + 日期）。约定：实现与文档冲突时，要么改实现要么改文档并注明原因；
重写历史的重构发生时同步更新对应文档。
大议题用文件夹收纳（如 [agent-loop/](agent-loop/)），文件夹内自带 README 索引。

## 体系

| # | 文档 | 域 | 一句话导读 | 状态 |
|---|---|---|---|---|
| — | [architecture/](architecture/) | **架构** | 结构总览（仓库 / crate / 模块 / 启动）+ [接口](architecture/interfaces.md)（crate 边界与关键 trait）——**先读这两篇** | 定稿 |
| 01 | [01-protocol.md](01-protocol.md) | 协议层 | 三端共享的纯类型契约：消息的一生、事件流、RPC 命名空间、配置往返 | 定稿 |
| 02 | [02-session-model.md](02-session-model.md) | 会话模型 | 群聊式房间 + append-only 事件流是唯一真相；项目锚定（workspace）也在这 | 定稿 |
| — | [agent-loop/](agent-loop/) | **Agent 内核** | 循环（含四家参照设计）、上下文管理器、持久化策略、后台执行，兼失败路径、行为框架、编辑信任 | 见夹内 README |
| — | [agent-tools/](agent-tools/) | **工具系统** | 四家工具系统源码级调研 + 本系统架构；沙箱设计（草案） | 02 定稿 / 03 草案 |
| 05 | [05-provider.md](05-provider.md) | 模型接入 | provider 是兼容性接口不是标准实现：三协议差异、模型发现、已知怪癖 | 定稿 |
| 06 | [06-tools-and-permissions.md](06-tools-and-permissions.md) | 工具与权限 | Tool trait、工具选型、bypass 模型的三道硬防线、审批流 | 定稿 |
| 08 | [08-knowledge.md](08-knowledge.md) | 知识库 | block 物理平铺逻辑建树、fractional indexing、Loro 可选同步 | 定稿 |
| 09 | [09-daemon.md](09-daemon.md) | 服务形态 | 一个 exe 多子命令、生命周期与退休、回环访问边界、热重载边界 | 定稿 |
| 10 | [10-tui.md](10-tui.md) | 终端客户端 | 三层分离（app/ui/run）、双速 tick、布局缓存、交互约定 | 定稿 |
| 11 | [11-web.md](11-web.md) | 桌面端 | Electron 三层 + daemon、renderer 分层、与 TUI 的同协议关系 | 定稿 |
| — | [vscode/](vscode/) | **VSCode 插件端** | 第三种 daemon 客户端：聊天面板（复用 web 渲染栈）、编辑器集成、IDE 上下文 IPC | 设计定稿（实施排第二批） |
| — | [roadmap/](roadmap/) | **实施路线图** | 从当前代码到「能用、好用」的三批规划：每项有现状证据、设计出处、落点与验收 | 执行中（第一批已完成） |

原 03（持久化）、04（执行引擎）、07（上下文管理）已并入 [agent-loop/](agent-loop/)，编号留空不回收。

调研笔记（输入材料，不进体系，不编号）：

- [notes-multi-client-architecture.md](notes-multi-client-architecture.md) — Codex / Claude Code / DeepSeek Harness 多端架构对比，孤儿进程问题的三种回避与一个正解
- [notes-pi-agent.md](notes-pi-agent.md) — Pi Agent 行为学习：steer、双阶段回复结束、checkpoint 压缩格式、中途换模型
- [notes-tui-visual-refinement.md](notes-tui-visual-refinement.md) — TUI 视觉与信息架构打磨（底部托盘收束、状态可视化；Tier 1 已并入 10-tui.md）

## 阅读路径

**新人首周（架构主干）**：[architecture/](architecture/)（整体）→ 01 → 02 → [agent-loop/](agent-loop/)（01 → 02）→ 09。先拿全局地图，再顺依赖链读协议契约、会话容器、执行循环、进程形态——读完就能对着代码定位任何一块。

**按域深入（改哪读哪）**：

- 改存储 / 会话恢复 → [agent-loop/04-persistence.md](agent-loop/04-persistence.md)（先读 02 的存储节）
- 改循环 / 排队 / 取消 → [agent-loop/02-Agent架构概览.md](agent-loop/02-Agent架构概览.md)
- 接新模型 / 修流式解析 → 05（先读 01 的消息模型）
- 加工具 / 动权限 → 06 与 [agent-tools/](agent-tools/)（先读 agent-loop/02 的工具批次节）
- 动上下文 / 压缩 / token 计量 → [agent-loop/03-context-manager.md](agent-loop/03-context-manager.md)（先读 02 的分层定位节）
- 知识库 / 文档编辑 → 08
- 终端交互 / 渲染性能 → 10
- 桌面端 / 项目切换 → 11
- VSCode 插件 / 编辑器集成 → [vscode/](vscode/)（先读夹内 README）
- 排优先级 / 看接下来做什么 → [roadmap/](roadmap/)

**参考背景（理解设计从哪来）**：两篇 notes——多端架构调研解释了为什么 daemon 是唯一真相，Pi 笔记解释了 steer 与压缩格式的设计来源；四家循环机制的完整对照在 [agent-loop/01-reference-loops.md](agent-loop/01-reference-loops.md)。
