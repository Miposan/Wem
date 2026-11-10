# zcode 的会话模型

> 材料：读 `temp/zcode` 源码得出（2026-10-03），行号是当时的状态。没查到的地方直接写「未找到」。

zcode 是一个 coding agent 产品：内核跑在本地，终端界面和桌面、网页界面连它。它的会话模型有几处和别家不一样：**内核不把事件流发给界面，发的是算好的当前状态**；**事件日志只在内存里，对话正文另存数据库**；**排队输入还有一张专门的表记账**。下面按「一句话背后经手什么 → 存在哪 → 客户端拿到什么 → 怎么恢复 → 多端怎么办」讲。

## 一、三个名字指同一个东西

| 名字                        | 出现在哪                    | 是什么                                                                                                          |
| --------------------------- | --------------------------- | --------------------------------------------------------------------------------------------------------------- |
| `Session` / `sessionId` | 运行时、服务接口、协议      | 权威名词，代码里以它为准（`apps/zcode-cli/packages/contracts/src/interfaces/session.port.ts:244`）            |
| `Conversation`            | 客户端协议（他们内部叫 V4） | 发给界面的那份状态，类型是`ConversationSnapshot`（`packages/shared/src/zcode-protocol-v4/snapshot.ts:469`） |
| `Task` / `taskId`       | 落库的旧名字                | 注释明确`taskId` 就是 `sessionId`（`packages/shared/src/zcode-task-types-core.ts:976`）                   |

三个名字都指同一个东西，读代码时要互相换算。

顺带交代一句「V4」：zcode 的客户端和内核之间有一套自己定的协议，代码在 `packages/shared/src/zcode-protocol-v4/`，他们内部叫 V4。界面上看到的一切（会话内容、会话列表、工作区配置）都由这套协议下发。

## 二、四样东西怎么接力

这一节先把机制讲通，再看代码。你发一句话之后，内核和界面之间会经手四样东西。

**事件日志**——内核内部的流水账。内核每做一件事就往里追加一条：收到用户消息、模型吐出一段字、工具开始跑、这一轮结束。每条只记「发生了什么」，不记「现在什么样」。它默认只在内存里，每个会话留最近 2000 条（出处见后文「什么落盘、什么只在内存」）。

**当前状态**——不是另存一份数据，而是**用事件日志算出来的**。例如「现在正在跑」是「收到了轮次开始、还没收到轮次结束」算出来的；「队列里有 2 条」是「2 条输入已接受、还没变成消息」算出来的。算完放内存里用，不落盘。

**消息**——对话正文（你说了什么、模型回了什么、工具返回了什么）。它同时存在于两处：事件日志里作为事实记一条，数据库里也逐条存一份。数据库那份是为了活过重启——恢复会话时靠它把历史读回来。

**快照**——给界面的那份。界面不长在内核进程里，看不到内核内存中的状态；它也懒得自己把那几千条事件重算一遍。所以内核把「当前状态」加上「界面要显示的那些行」打包成一份发过去，这份就是快照。初次进会话、断线重连时发整份，之后每有一点变化只发变化的那几行、那一块状态（增量）。

一句话的完整路径：

1. 你在界面发一句话 → 客户端把一条**命令**发给内核（命令带编号，重发不会重复执行）。
2. 内核开始跑这一轮，每做一件事往**事件日志**追加一条。
3. 界面该显示什么，由内核从**当前状态**里算好，编码成**快照**或**增量**发给客户端。
4. 消息正文同时写进**数据库**，重启后读得回来。

下面两个对象就是这套分工在代码里的样子。

### 进程里的 `Session`（`session.port.ts:244`）

```ts
export interface Session {
  id: SessionId;
  config: SessionConfig;               // 协作模式、上下文窗口、traceId
  eventStore: SessionEventStorePort;   // 事件日志（默认只在内存里）
  projection: SessionProjection;       // 由事件算出来的当前状态
  eventReducer: EventReducerPort;      // 算这个状态用的计算器
}
```

一个 id、一份配置、一条事件日志、一个算状态的机器，外加算好的当前状态；会话的内容不在这个对象里，它只是一个把手。建会话、恢复、从某个历史点另开一条、查询，由 `SessionManagerPort` 负责（同文件 `:230`）。

### 给客户端的状态快照（`snapshot.ts:469` 起）

快照的字段就是上面说的两块：前一半是当前状态（在不在跑、能不能停、排队几条、等谁审批、有哪些后台任务和子 agent），后一半是界面要显示的那些行。下面对类型名做了缩写，原文件里都是完整的 schema 名：

```ts
export const conversationSnapshotSchema = z.object({
  sessionId, logEpoch, seq, revision, protocolVersion,   // 对齐用，含义见后文
  control,            // 能不能停、重试中没有
  availability, inputRouting,
  meta,               // 标题
  config,             // 模型、思考档、协作模式
  usage,
  queue,              // 排队的输入
  pendingInteractions,// 等审批、等回答
  pendingCommands,
  backgroundWorks,    // 后台任务
  subagents,          // 子 agent
  workflowRuns,
  goal,               // 目标
  plan,               // 计划
  workspaceHookAdmission,
  rows,               // 界面要显示的那些行
});
```

## 三、边界：一条绑工作区的连续对话

- **绑工作区**：会话行上的 `directory` 是工作目录，`workspace_id` 是工作区身份。恢复时工作目录、记忆系统用的工作区身份都从会话行取，不沿用进程启动时的（`core/src/runtime/methods/resume.ts:120-130`）。
- **一个会话里有多个轮次**：每轮一行 `turnHeader`，带轮次 id 和这轮花了多少时间（`rows.ts:58`）。
- **一个会话里有多个后台执行单元**：`backgroundWorks` 的种类有 bash、子 agent、workflow 三种（`snapshot.ts:367`）。
- **子 agent 是独立的子会话**：每个子 agent 有自己的会话 id（`subagentProjectionStateSchema.childSessionIds`，`snapshot.ts:395`），但会列在父会话快照的 `subagents` 里，所以界面里能切过去看。
- **可以分叉**：会话行上的 `parent_id` 记来源会话，配合 `forkedFromTaskId`，形成一条分叉链；会话内回退另用一个编号 `branchGeneration` 区分回退后的分支（`resume.ts:100`）。
- **会话状态有六个取值**（`snapshot.ts:28`）：`draft`（刚建好、还没说话）、`prewarming`（预热中）、`running`（在跑）、`completedSuccess`（正常结束）、`completedInterrupted`（被打断）、`error`。其中 `draft` 只在内存里，CLI 一重启就没了。

## 四、存在哪：一个 SQLite 库

库文件是 `~/.zcode/cli/db/db.sqlite`（`adapters/src/storage/session-store/paths.ts:7`），用 SQLite 的 WAL 模式（允许多个读、一个写）。另一种落盘格式（代码里叫 v2）是每个会话一个 JSON 文件，路径是 `~/.zcode/v2/sessions/{工作区哈希}/{会话id}.json`；从那种格式迁过来的会话，在 `session.migration_source` 里留了痕迹。

会话在盘上是三样东西：**会话行**（`session` 表，一行一个会话）、**消息**（`message` 加 `part` 两张表，一行一条消息、一行一个片段）、**要长期留存的事件**（`session_entry` 表）。

表按用途分五类（建表语句都在数据库升级脚本里 `adapters/src/storage/session-store/migrations.ts`）：

| 类别         | 表                                                                  | 记什么                                                                                                                                            |
| ------------ | ------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------- |
| 会话与元数据 | `session`                                                         | id、项目、工作区、来源会话、工作目录、标题、摘要增删行数、回退状态、权限模式、创建/更新/压缩/归档时间、任务类型（`migrations.ts:12`、`:230`） |
| 会话与元数据 | `permission`、`input_history`                                   | 项目级的权限规则；跨会话共用的输入历史                                                                                                            |
| 消息         | `message`、`part`、`todo`                                     | 一条消息和它的若干片段（正文都存成 JSON）、会话里的待办                                                                                           |
| 长期事件     | `session_entry`                                                   | 八种要活过重启的事件，见下                                                                                                                        |
| 输入账本     | `session_input`                                                   | 每条输入的去向，见后文「输入账本」一节                                                                                                            |
| 用量与目标   | `model_usage`、`turn_usage`、`tool_usage`、`session_target` | 每次模型调用的明细（请求 id、第几次重试、起止时间、第一个字什么时候出来、为什么结束、调了几个工具）、目标与预算                                   |

两处细节值得记：

1. **`message` 和 `part` 都有一个 `sequence` 列**（`migrations.ts:546`）。为什么需要它：光靠时间戳定不了顺序——同一毫秒内可能乱序，而且不同版本的二进制可以同时写同一个库，旧版本插入的行没有这个列。数据库升级脚本的注释里记了实测数字：本机 331 个会话里，1690 条消息、5933 条片段是空的（`migrations.ts:597`）。
2. **要长期留存的事件有七种**（`session-store.port.ts:803-812`）：目标完成校验、shell 选择、模型选择、执行状态、用户输入的自动处理、工作区检查点、工作区文件回退点。注释里还有一条约束：写这类事件只更新它自己的时间，不能把会话的「最近活动时间」顶成刚刚。

## 五、输入账本 `session_input`

这是 zcode 会话模型里最有特点的一块，单独说。

**每条输入在执行前先记一笔**，状态有五种：

| 状态          | 意思                                                                           |
| ------------- | ------------------------------------------------------------------------------ |
| `admitted`  | 已接受（排队中，或等着注入）                                                   |
| `promoted`  | 已经变成对话里的一条用户消息（和消息写进数据库是同一步：要么都成，要么都不算） |
| `cancelled` | 用户把排队里那条删掉了                                                         |
| `discarded` | 恢复会话时按裁决丢掉（重启不保留队列），或者清空会话时丢掉                     |
| `failed`    | 已接受但运行时没启动起来；保留这个终态，重启时不许再改成别的                   |

投递方式有三种：`startNow`（立刻起一轮）、`guide`（等当前这轮走到下一步时插进去）、`queue`（排队，等这轮结束）（`migrations.ts:717`）。

**为什么要这张表**，建表注释写得最直接（`migrations.ts:687`）：

> 队列与唤醒如果只存在进程内存里（事件日志也是内存的），崩溃就静默丢了；账本让「队列消失了、但也没进历史」这件事不可能悄悄发生，同时给输入类命令提供了重启后仍有效的去重依据。

还有一条：`startNow` 也要先记这一笔——即使 CLI 在应答之后、消息真正落库之前崩溃，恢复端也能把这条输入明确标成 `discarded`，不会让它凭空消失（`session-store.port.ts:838-845`）。

## 六、什么落盘、什么只在内存

|                    | 内容                                                                                                                                                                                                                         |
| ------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **落盘**     | 消息和片段、待办、七类长期事件、输入账本的每条记录、用量明细、目标与预算、会话行上的标题/目录/模型/权限模式                                                                                                                  |
| **只在内存** | 事件日志（默认内存实现，只留最近 2000 条）、队列（`snapshot.ts:208` 写明「不持久化，裁决：CLI 进程死亡即丢，客户端对账后由用户决定重发」）、等审批与等回答的交互、待执行的命令、连接与订阅、重试状态、`draft` 状态的会话 |

事件日志的默认实现在 `bootstrap/src/app/create-app.ts:730`，每会话只留最近 2000 条（`packages/shared/src/zcode-protocol-v4/core.ts:74`）；追加时先写内存，少数要长期留存的那几类再落库（`core/src/runtime/methods/events.ts:105`）。

## 七、客户端协议的细节

- **三条订阅主题**：会话内容、会话列表、工作区配置（`transport.ts:297` 的三选一），界面按需要订哪几条。
- **增量只有五种操作**（`delta.ts:55-67`）：追加一行、替换一行、删一行、改一行的局部、改一块当前状态。这五种是**说死的**，这是刻意的（`delta.ts` 文件头）：没有「在中间插一行」、没有「移动一行」、没有字段级补丁；表达不了的变化就整份重发，让客户端少写分支、少出错。
- **三个编号各管一段**：`seq` 标这份状态对应到事件日志的哪个位置；`revision` 标状态本身的第几版；`logEpoch` 标事件日志是哪一代（对不上说明日志被换过，整份重来）。
- **列表和详情分开**：侧栏只收会话列表的轻量摘要——标题、状态、有没有后台任务、待处理的**数量**、最近活动时间、最后一条回复的前 120 个字；问题原文、命令、答案这些内容不下发（`sessions-index.ts:29`）。

## 八、恢复

- **同一个会话的并发恢复只做一次**：客户端订阅一个当前没在跑的会话时，`ColdSessionResumeCoordinator` 按会话 id 把并发请求合成一个（`flights` 表，`bootstrap/src/zcode-protocol-v4/cold-session-resume.ts:43`）；恢复不了就返回结构化的错误码（`sessionNotFound` 或 `resumeFailed`）。
- **恢复都做什么**（`core/src/runtime/methods/resume.ts:59` 起）：读会话行（已归档的直接判不存在）→ 修工作区路径 → 读全部消息 → 取回退信息与分支编号 → 恢复工作目录、任务类型、记忆用的工作区身份 → 重建消息历史 → 恢复「读过哪些文件」的记录 → 恢复 shell 选择 → 取回环境信息 → 恢复待办、目标、工作区检查点与文件回退点。

## 九、多端与进程

- **一个工作区一个内核进程**：`ZCodeAgentProcessManager` 按工作区收敛——已经在跑的复用，正在启动的等同一个启动过程（`packages/services/src/zcode-agent/zcodeAgentProcessManager.ts:539`、`:840-877`）。同一个工作区不会起两个。
- **多个客户端看同一个会话**：每条连接各自持一份订阅，客户端模式分「桌面连续流」和「网页/手机可重放流」两种。
- **有服务端形态**：`packages/zcode-server-cli` 提供 `serve --supervisor`，服务端是 HTTP 加 WebSocket，另有一个数据目录级的锁。
- **没有会话级的跨进程锁**（未找到）；不同版本的二进制可以同时写同一个库——「存在哪」一节里那个 `sequence` 为空的问题就是这么来的。

## 十、和我们的对照

|                      | zcode                                                | 我们                                                         |
| -------------------- | ---------------------------------------------------- | ------------------------------------------------------------ |
| 会话对象             | 运行时`Session` 很薄（id、配置、事件日志、计算器） | `Session` 自己握着成员表、取消令牌、事件广播通道           |
| 客户端拿什么         | 算好的状态加快量，表达不了就整份重发                 | 原始事件流，客户端自己算                                     |
| 排队输入             | 队列不落盘，另有`session_input` 一张表记去向       | 队列落进事件流（`input_queued`/`input_claimed`），能重投 |
| 子 agent             | 独立子会话，同时列在父会话的状态里                   | 同一会话里的成员（成员表加视角）                             |
| 顺序怎么保证         | 消息行上的`sequence` 列（光靠时间戳不够）          | 事件流的`seq`，单写者单调递增                              |
| 标题、模型、权限模式 | 存在会话行上                                         | 存在`session_meta` 事件里，改配置追加一条                  |

## 十一、可以借鉴的四点

1. **输入账本**：把每条输入的去向记成一张表，条目带终态和原因。它解决的不是功能，是「静默丢」——我们靠事件流里的 `input_queued`/`input_claimed` 也能重投，但没有「失败」这类终态和原因。
2. **客户端协议只用五个操作**：说死五种增量，表达不了就整份重发。客户端要写的分支少，出错面小。
3. **列表和详情分开**：侧栏只发摘要和计数，不发问题、命令、答案这些内容。
4. **并发恢复合成一次**：同一个会话被多个客户端同时打开时，恢复只做一遍。

## 附：读过的关键文件

- 运行时与接口：`apps/zcode-cli/packages/contracts/src/interfaces/session.port.ts`、`session-store.port.ts`
- 客户端协议：`packages/shared/src/zcode-protocol-v4/snapshot.ts`、`rows.ts`、`delta.ts`、`transport.ts`、`sessions-index.ts`
- 存储：`apps/zcode-cli/packages/adapters/src/storage/session-store/migrations.ts`、`paths.ts`
- 恢复与生命周期：`apps/zcode-cli/packages/core/src/runtime/methods/resume.ts`、`events.ts`、`apps/zcode-cli/packages/bootstrap/src/zcode-protocol-v4/cold-session-resume.ts`
- 多端与进程：`packages/services/src/zcode-agent/zcodeAgentProcessManager.ts`、`zcodeAgentConnectionScope.ts`
