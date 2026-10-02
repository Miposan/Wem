# 第二批「好用」

> 状态：已完成（2026-10-02 当日续作实施；VSCode 端 v0.1 构建通过、运行时验证留在实机 F5）。
> 读完这篇你能回答：**第二批「好用」要把哪几块补齐？七项改动各自原来是什么样、改成什么样、落在哪里、怎么验收？实施时哪些地方跟设计不一样，为什么？**
> 这一批是路线图三批里的第二批。三批怎么划分、从哪读起，见 [README.md](README.md)。

## 这一批要解决什么

第一批解决的是「别掉链子」。这一批要回答的是另一个问题：**从「一个能跑任务的终端」变成「三个界面里都能一起干活的搭档」。** 具体差在四件事上：

1. **终端界面的细节还没补齐**——工具跑到哪一步了看不见，审批弹窗里看不到要执行的具体命令和路径，后台任务在界面上既没状态也没法终止，切了会话 token 计数还挂着上一个会话的数。
2. **只有终端一个界面**——网页桌面端有，VSCode 那里是空的。
3. **改动没有回头路、也没有审查的地方**——agent 改了文件，用户事前没看过 diff（默认 bypass 模式下），事后也没有任何入口能退回原状；唯一的查看入口是一份只读的 `git diff --stat`。
4. **图片发不进去**——读图的链路是完整的，但用户没有任何入口把图片交给模型。

这一批的目标：TUI 补齐细节、VSCode 端立起来、改动可撤销可审查、图片能发进来。设计稿在 [09-clients/vscode/](../09-clients/vscode/README.md)（2.2）、[08-edit-trust.md](../04-agent-loop/08-edit-trust.md)（2.3、2.4）、[05-tools-and-permissions.md](../05-agent-tools/05-tools-and-permissions.md) 设计三（2.6）。下面每一项同样按**现状 / 动作 / 落点 / 验收**四件事写，已经做完的则写在开头的「实施注记」里。

## 实施注记（2026-10-02）

这一节是实施完成之后补的记录，写清每一项最终落地成什么样，与设计有出入的地方也记在这里。

- **2.1 TUI 完善包**：五项全部落地（工具进度进卡并终态清空、审批卡片带 Command/Path/Patch 关键参数与结构化风险标签、/agents 长任务段可选可操作——Enter 看输出 d 终止（经 `session.task_terminate` / `session.task_output` RPC，与模型侧同一停止/读入口）、token 随会话切换归零、工具卡摘要消费 ToolCallEnd 的 summary 字段）。
- **2.2 VSCode 端**：新工程 `wem-vscode/`（宿主 + webview + 编辑器集成 + IPC server）。与设计的出入见 [09-clients/vscode/04-engineering.md](../09-clients/vscode/04-engineering.md) 实施注记（全目录 alias 零改动复用 wem-web、electronFS 接缝注入替代 props 化、新增 `session.list_files` RPC）。
- **2.3 撤销**：`sessions/snapshots.rs` 的 SnapshotStore + 编辑工具落盘前的编排（快照出口，轮内去重挂在 AgentLoop 实例）+ `/rewind`（TUI 浮层；恢复前自动存「撤销前」点，撤销自身可再撤销；服务端 SystemNotice 告知模型）。快照不落事件流（附属数据，文件系统为唯一存储）——设计修订见 [08-edit-trust.md](../04-agent-loop/08-edit-trust.md)。
- **2.4 审查**：数据层就绪（快照原文 + patch 结果；hunk 落点记录随 VSCode 端 diff 交互一起做）；交互 UI 归 VSCode 端 v0.2。
- **2.5 贴图**：协议附件通道（ChatParams.attachments → 会话数据目录物化 → 消息内 Image 块）、投影层统一缩放（超载图重编码 PNG，不再报错让模型自救；file_read 的读取上限放宽到 50MB 防手滑）、TUI 的 `@图片路径` 入口（发送时拆 token 为附件）；Web 端入口（拖拽/粘贴）与 VSCode 端（webview 剪贴板）随各自批次。
- **2.6 审批补全**：判定链定序（session allow 压在 ask 与危险路径之前）、所有 Ask 生成精确到本次目标的建议、TUI 的 a（始终允许）/d（始终拒绝）就位；Web/VSCode 端浮层随批次。
- **2.7 daemon 小修**：错误文案改 Display + SessionBusy 整句中文；孤儿会话（创建未发消息）恢复时物化补索引；死代码清理（`list_rows_by_session` 链）。

## 2.1 TUI 完善包

四项独立小改，一次收掉。

- **工具进度进卡**：`ToolProgress` 事件现在只作为系统提示条插进消息流（app/agent_events.rs:165-169，注释自认「挂到工具卡片内的进度行待渲染统一时做」）——改成渲染在对应工具卡内部的状态行。
- **审批卡片带命令与路径**：卡片目前显示引擎的中文说明，不显示要执行的具体 command / 要写的 path（用户只能看到消息流里那张截断 60 字节的工具卡）。审批事件本就带 tool_name 与 args（event.rs:93-99），客户端解构时丢弃了——在卡片里渲染完整 command / path（截断显示）。
- **/agents 长任务可操作**：全景里后台任务段只显示 id + 命令，无状态、无输出、无按键（picker.rs:454-468）。补上状态展示、输出查看（走 task_output 同款入口）、终止键（走 task_terminate）。
- **token 统计按会话重置**：footer 与 /cost 显示的是 TUI 启动以来累计，切换会话不清零（env.rs:10-11；无清零点）——在会话切换/新建路径上重置，或改从 daemon 的 usage 事件取会话累计。
- **工具卡摘要消费事件字段**：`ToolCallEnd` 已带 `summary`（工具自报的界面摘要），TUI 仍按工具名分派计算摘要（agent_events.rs:170-172 注释自认「待渲染统一时做」）——改为直接消费事件字段，落实「客户端不按工具名分派」的设计目标。

**验收**：手动过四项——跑一个带进度的长工具看卡内进度；触发一次危险命令看卡片里有完整命令；/agents 里终止一个后台任务；切换会话后 footer 归零。

## 2.2 VSCode 插件端

- **现状**：不存在。协议面（WS JSON-RPC + agent.event 推送）、IDE 上下文链路（UserContext.ide_context + TUI 侧的 IPC 客户端）、可复用的聊天 UI（wem-web 的 chat-kit / ChatView）都已具备——缺的是插件本体。
- **动作**：按 [09-clients/vscode/](../09-clients/vscode/README.md) 全套设计实施，v0.1 范围：侧边栏聊天面板（复用 wem-web 的聊天渲染栈，经宿主转发连 daemon）、审批交互、编辑器上下文采集与上报、选区右键动作、daemon 生命周期托管（探测优先）、IDE IPC server（照 Codex 协议，顺带让 TUI 拿到上下文）。
- **落点**：新目录 `wem-vscode/`（TypeScript + esbuild/vite；详见 [09-clients/vscode/04-engineering.md](../09-clients/vscode/04-engineering.md)）。
- **验收**：VSCode 里完整走一遍——打开项目、面板发消息、看到流式回复与工具卡、审批可点、右键把选区发给 agent、TUI 同时能借道插件拿 IDE 上下文；daemon 未启动时自动拉起、窗口关完自动退休。

## 2.3 编辑信任：撤销与快照

- **现状**：agent 改动没有文件快照，没有任何回退入口——bypass 模式下用户事先没看过 diff，事后只能靠 git，而改动可能和自己的未提交工作混在一起。
- **动作**：编辑工具（apply_patch / file_write）落盘前把目标文件原文存入会话数据目录（`sessions/<id>/snapshots/`，按 turn 聚合索引）；事件流记快照点（供恢复与 UI 列表）；新增 `/rewind`（TUI 命令 + VSCode 命令）列出快照点并恢复选中；保留策略按会话寿命 + 条数上限。设计见 [08-edit-trust.md](../04-agent-loop/08-edit-trust.md)。
- **落点**：tools/（快照挂钩与共享守卫）、sessions（存储与事件）、两端 UI。
- **验收**：让 agent 改三个文件 → /rewind 列出该轮快照点 → 恢复后三个文件逐字节回到改前；快照随会话销毁清理。

## 2.4 改动审查面

- **现状**：唯一的查看入口是只读 `/diff`（git diff --stat + 未跟踪列表），无逐 hunk 审阅、无接受/拒绝。
- **动作**：在 2.3 的快照数据上做审查——工具结果携带结构化 patch 数据（文件、hunk、前/后文），VSCode 端用原生 diff 编辑器打开（接受/拒绝逐 hunk 或整文件）；TUI 端先保持只读展示，VSCode 端承载完整审查交互。设计见 [08-edit-trust.md](../04-agent-loop/08-edit-trust.md)。
- **落点**：tools/apply_patch.rs（结果结构）、wem-vscode（审查 UI）、protocol（结果形状）。
- **验收**：VSCode 里 agent 改文件后打开 diff，逐 hunk 拒绝一个——被拒的 hunk 恢复到原状，其余保留。

## 2.5 贴图输入

- **现状**：读图链路完整（file_read → Image 块 → 三协议投影 → 无 vision 模型降级），但用户没有任何入口把图片交给模型：ChatParams 只有 `message: String`。
- **动作**：协议层 ChatParams 加附件（图片路径数组）；图片物化到会话数据目录、消息块存路径（与工具结果的 Image 块同构）；三端入口——TUI 粘贴图片路径 / 拖拽（终端能力有限，先支持路径粘贴与 `@` 补全图片文件）、Web 拖拽与粘贴、VSCode webview 剪贴板粘贴（paste 事件直接拿 blob）。上限与缩放策略归 provider 投影层统一（超限自动缩放，不再报错让模型自救）。
- **落点**：protocol/session.rs、daemon/ws、三端 UI、provider 投影（缩放）。
- **验收**：VSCode 面板里 Ctrl+V 一张截图 → 消息带上图片 → 模型（有 vision）描述出图内容；无 vision 的模型收到文字占位不报错。

## 2.6 审批决定补全

- **现状**：审批四选一的「始终允许」只在工具 Confirm 型（危险命令）可用；ask 规则与危险路径触发的审批 suggestions 为空，`a` 键退化为「仅此一次」；DenyAlways 在 TUI 没有入口。设计（五选一 + allow_session 落 session 级 allow 规则 + 判定顺序调整）已在 [05-tools-and-permissions.md](../05-agent-tools/05-tools-and-permissions.md) 设计三定稿。
- **动作**：照设计实施——引擎为所有 Ask 生成规则建议；apply_approval 补 allow_session；三端审批浮层四选一改五选一（TUI / Web / VSCode）。
- **落点**：permission/engine.rs、三端 UI。
- **验收**：对一条危险路径确认「本会话始终允许」——同类调用后续免问；换一个会话重新询问。

## 2.7 daemon 小修包

三处独立小改，与 2.1 同批顺手。

- **错误文案**：daemon 边界把 `format!("{e:?}")` 换 `{e}` 并按场景写面向用户的整句（handler.rs:243 等；如 SessionBusy → 「上一轮还在执行，请等它结束或按 Ctrl+C 中断」）。
- **孤儿会话**：创建后从未发消息的会话只有流里的 Meta 行、没有 sessions 索引行，重启后够不到（manager.rs:190 依赖索引行）——在会话列表查询里合并这类孤儿，或创建时即写索引行。
- **后台任务单一来源**：任务清单的内存表与 DB 行两套数据（`list_rows_by_session` 无调用方）——重启后 /agents 看到旧行、模型 task_list 看不到。启动时把 DB 残留行回灌内存表并标 interrupted，双源合一。

**验收**：三项各一例手动验证（错误提示可读；重启后孤儿会话在列表里可恢复；重启后 task_list 与 /agents 一致）。

---

**上一篇** [01-available.md](01-available.md)（第一批「可用」）。**下一篇** [03-ecosystem-security.md](03-ecosystem-security.md) 讲第三批「生态与安全」：连接的鉴权、敏感文件保护、可扩展面、容灾与成本、hook 事件集、检索。三批的划分和入口见 [README.md](README.md)。
