# 其他 coding agent 的 session 与 agent 设计

晚上你让 agent 修一个登录 bug。主 agent 读文件、改代码，又派发了一个子 agent 去跑测试。子 agent 跑完回到待机，第二天你打开终端说“继续上次那个 bug”。

这时系统要回答四个问题：

- 恢复的是哪段对话？
- 现在是谁在跑，还是谁已经休眠（执行体卸掉、只留身份和历史）？
- 子 agent 的身份和它做过的事存在哪？
- 哪些状态可以丢，哪些必须留着？

四家 coding agent 都回答了这四个问题，但答案不在同一个对象里。这里比较的是**状态被放在了哪里**，不比功能多少。

范围限定为单设备；不展开记忆、多设备同步和工具权限细节。

## 一、先统一五个词

后文反复用到这五个词，先把口径定下来：

| 词 | 白话定义 |
|---|---|
| **对话档案** | 能恢复的完整记录：说过什么、调用过什么、结果是什么 |
| **运行现场** | 正在执行的状态：谁在跑、排了什么队、能不能停 |
| **Agent** | 这段对话里的一个参与者或执行者 |
| **执行单元** | 一轮、一步，或一次模型调用加工具批次（一次模型调用要求的一组工具） |
| **Session** | 用户看到的一段对话 |

```mermaid
flowchart TB
    record["档案层<br/>发生过什么：可恢复的记录"]
    runtime["运行层<br/>现在谁在跑：状态 / 队列 / 取消"]
    exec["执行层<br/>这一次怎么做：一轮 / 一步 / 工具批次"]

    record --> runtime --> exec
```

“Session”在四家里不是一个意思：有时它指档案，有时指运行现场，有时两者都指，有时只是一个很薄的身份对象。后文统一用上面五个词描述，避免被名字带着走。

## 二、四家用同一把尺子

每家都回答同样四个问题：

1. 对话档案是什么？
2. 运行现场是什么？
3. Agent 是什么？
4. 子 agent 怎么表示？

### Codex：Thread 是档案，Session 是现场

你按 `thread/resume` 继续一条对话时，恢复的是一条 Thread 的 rollout（逐条记录的对话日志）。真正开始回答时，内核会为这条 Thread 建立或恢复一个 Session。

```mermaid
flowchart TB
    thread["ThreadId + rollout<br/>对话档案"]
    handle["CodexThread<br/>句柄"]
    session["Session<br/>运行现场"]
    state["SessionState<br/>history / 配置 / 限额"]
    turn["ActiveTurn<br/>当前任务"]
    queue["InputQueue<br/>忙时输入"]

    thread --> handle --> session
    session --> state
    session --> turn
    session --> queue
```

关键事实：

- **档案**：Thread + rollout。`protocol/src/session_id.rs` 里，`SessionId` 和 `ThreadId` 是同一个 UUID 的两种写法。
- **运行现场**：`core/src/session/session.rs` 的 `Session` 持有 `thread_id`、`SessionState`（其中有 `history`）、`active_turn`、`input_queue` 和运行期 `services`。
- **Agent 与子 agent**：没有独立的 Agent 对象；一个 Thread/Session 就是一个 agent。子 agent 是另一个 Thread，`SessionMeta` 带 `parent_thread_id`，fork 出来的还带 `forked_from_id`。

一个 Session 同一时间最多跑一个任务；忙时输入进 `InputQueue`，等下一轮再合并。

取舍：档案和现场分开，恢复、分叉、多客户端都围绕 Thread 做，边界很稳；代价是概念多一层，读代码时要一直区分 Thread 和 Session。

### Claude Code：session 就是那份 transcript

你执行 `claude --resume` 时，恢复的是一份 transcript（对话记录文件），路径大致是：

```text
~/.claude/projects/<文件夹>/<sessionId>.jsonl
```

恢复会话就是按 session id 把这份 JSONL（每行一个 JSON 对象的记录文件）读回来。

```mermaid
flowchart TB
    sid["SessionId + transcript<br/>对话档案"]
    engine["QueryEngine<br/>会话生命周期"]
    query["query()<br/>执行循环"]
    state["State<br/>messages / counters / transition"]

    sid --> engine --> query --> state
```

关键事实：

- **档案**：session 的 transcript 文件。
- **运行现场**：`QueryEngine` 管会话生命周期，`query()` 是循环，`State` 保存消息、轮数、重试计数和这次为什么继续。
- **Agent 与子 agent**：没有独立的 Agent 对象，session 就是这个 agent；子 agent 另开一个 session，带 `parentSessionId`（`src/bootstrap/state.ts` 的 `STATE.parentSessionId`）。

取舍：档案和现场合在一起，模型简单，恢复就是接着文件聊；重试、续写、压缩都收在循环内部，用户不容易看到中间错误。代价是循环很大，恢复、重试、压缩、工具执行都挤在同一个执行路径里。

### zcode：Session 很薄，事实、投影、输入账本分开

你打开一个会话时，zcode 先读消息表恢复正文，再用事件日志算出当前状态，最后把一份快照发给客户端。

```mermaid
flowchart TB
    session["Session<br/>id + config"]
    events["EventStore<br/>事件日志"]
    projection["Projection<br/>当前状态"]
    messages["SQLite 消息表<br/>持久正文"]
    ledger["session_input<br/>输入账本"]
    client["客户端<br/>快照 + 增量"]

    session --> events
    events --> projection
    messages --> projection
    ledger --> projection
    projection --> client
```

关键事实：

- **档案**：消息表保存正文，长期事件表保存需要活过重启的事件；事件日志默认只在内存里，用来算当前状态。
- **运行现场**：`apps/zcode-cli/packages/contracts/src/interfaces/session.port.ts` 的 `Session` 只有 `id`、`config`、`eventStore`、`projection`、`eventReducer` 这几样核心成员；投影是从事件算出来的“当前状态”。
- **Agent 与子 agent**：没有独立的 Agent 对象，session 就是这个 agent；子 agent 是独立子会话，列在父会话的 `subagents.childSessionIds` 里。

客户端拿的是快照和增量：快照是整份当前状态，增量是只发发生变化的部分。每条输入还有一份 `session_input` 账本，状态从 `admitted` 到 `promoted`、`cancelled`、`discarded` 或 `failed`，避免“队列消失了、但也没进历史”。

取舍：多客户端和崩溃恢复更稳，客户端不用自己重放事件；代价是 Session、事件日志、投影、消息表、输入账本之间要保持一致，对象更多。

### Pi：会话是一棵树，执行是树上的游标

你继续一条 Pi 会话时，恢复的是一棵 JSONL 条目树。每条记录是一个 entry（条目），带 `id` 和 `parentId`；当前对话就是从当前 leaf（叶子节点）往上走到 root 的那条路径。

```mermaid
flowchart TB
    tree["Session 树<br/>entry: id / parentId"]
    mainLeaf["main lane 的 leaf"]
    subLeaf["sub lane 的 leaf"]
    main["main lane<br/>模型 / 队列 / 一个 operation"]
    sub["sub lane<br/>模型 / 队列 / 一个 operation"]
    harness["harness<br/>驱动 / 持久化 / 恢复"]
    loop["agentLoop<br/>无状态循环"]

    tree --> mainLeaf
    tree --> subLeaf
    main --> mainLeaf
    sub --> subLeaf
    harness --> main
    harness --> sub
    main --> loop
```

关键事实：

- **档案**：JSONL entry 树。消息、压缩摘要、分支摘要、扩展状态都是 entry；`/fork` 另存一个新文件，`/clone` 复制当前分支。
- **运行现场**：harness 在树上面引入 lane（会话树上的命名游标）。每个 session 有一个 `main` lane；每个 lane 有自己的 leaf、模型配置、队列，以及最多一个正在进行的 operation（一次被接受的工作，比如一轮执行、压缩或导航）。
- **Agent 与子 agent**：没有独立的 Agent 对象；agent 可以看成一个 lane 的 cursor、模型配置、队列和无状态 `agentLoop` 的组合。额外 lane 可以承载子 agent 或并行工作；Pi 的 coding-agent 本体把子 agent 当扩展，不内置成核心对象。

`agentLoop` 本身不持有队列，也不负责落盘。排队消息从哪来，由外部回调 `getSteeringMessages` 和 `getFollowUpMessages` 提供；下一轮要不要换模型或上下文，由 `prepareNextTurn` 决定。持久化分成三样：entry 树只追加，registers 存当前可变状态（lane、operation、待写入内容），usage ledger 存用量流水；恢复时读 operation 的当前状态，而不是从头重放整条日志。

取舍：分支和回退是一等能力，循环很薄，状态和恢复放在 harness 里；代价是会话树、lane 和 operation 状态都要维护，存储结构比线性事件流复杂。

## 三、横向对照

| 系统 | 对话档案 | 运行现场 | Agent 对象 | 子 agent |
|---|---|---|---|---|
| Codex | Thread + rollout | Session | 没有独立 Agent；Thread/Session 即 agent | 独立 Thread |
| Claude Code | transcript | QueryEngine + query | 没有独立 Agent；session 即 agent | 独立 session |
| zcode | 消息表 + 长期事件 | Session + projection | 没有独立 Agent；session 即 agent | 独立子 session |
| Pi | JSONL entry 树 | harness 的 lane | 没有独立 Agent；lane + 无状态 loop | 额外 lane，coding-agent 本体当扩展 |

| 系统 | 忙时输入 | 客户端拿什么 | 恢复单位 |
|---|---|---|---|
| Codex | InputQueue | Op/Event | Thread |
| Claude Code | QueryEngine 排队 | 生成器事件流 | session |
| zcode | 输入账本 + 队列 | 快照 + 增量 | session + 消息表 |
| Pi | lane 队列 + 回调取消息 | harness 事件 | session 树 + leaf |

四家的形状可以归纳成三种：

- **档案与现场分离**：Codex。Thread 是档案，Session 是现场；恢复和分叉围绕 Thread 做。
- **档案就是现场**：Claude Code。session 既是记录文件，也是运行入口；复杂度集中在循环里。
- **会话是树，执行是游标**：Pi。历史是一棵树，执行者是停在某个 leaf 上的 lane。

zcode 归不进这三种形状，它有两处单独值得看：“投影 + 输入账本”。前者解决客户端如何拿到当前状态，后者解决输入如何不静默丢失。

## 四、四个可复用的设计模式

| 模式 | 解决什么问题 | 代价 | 典型 |
|---|---|---|---|
| 档案与现场分离 | 恢复、分叉、多客户端不必把执行状态塞进档案 | 多一层概念，读代码要区分两个对象 | Codex 的 Thread / Session |
| 当前状态投影 + 快照/增量 | 客户端不用自己重放事件、算当前状态 | 服务端要维护读模型，并保证投影可重建 | zcode 的 `projection` 与客户端快照 |
| 会话树 + 游标 | 历史可以分叉，多个执行者可以停在同树的不同节点 | 存储和恢复要处理 entry、leaf、lane 和 operation | Pi 的 entry 树与 lane |
| 输入账本 + 可恢复队列 | 输入不会因为进程崩溃或队列消失而静默丢失 | 多一套状态和终态要维护 | zcode 的 `session_input` |

这四个模式不是互斥的。Codex 用了分离；zcode 在分离之外又加了投影和账本；Pi 用树和游标把“历史位置”与“执行位置”拆开。

## 五、两种子 agent 模型

四家最后都绕不开同一个选择：子 agent 是同一段对话里的成员，还是另一段独立会话。

```mermaid
flowchart LR
    subgraph member["同会话成员"]
        s1["Session"] --> m1["main"]
        s1 --> a1["sub"]
        a1 -.->|汇报结果| m1
    end

    subgraph child["独立子会话"]
        s2["父 Session"] --> c2["子 Session"]
        c2 -.->|结果交回| s2
    end
```

| 维度 | 同会话成员 | 独立子会话 |
|---|---|---|
| 用户看到 | 一条对话 | 多条可切换的对话 |
| 子 agent 历史 | 自己的流，主对话只收汇报 | 自己的 session/thread |
| 隔离 | 上下文隔离，但共享会话生命周期 | 会话级隔离更彻底 |
| 并行 | 受主会话调度 | 天然并行，可独立恢复 |
| 代价 | 成员表、休眠、汇总更复杂 | 跨会话通信、UI 切换更复杂 |

同会话成员适合“用户只想看到一条对话，背后有多个执行者”的产品；独立子会话适合“每个子 agent 都可以单独打开、恢复、分叉”的产品。选择取决于产品承诺，不取决于哪一种实现更省事。

## 设计精华

1. **先分清档案、现场和 Agent 身份，再谈 session 里放什么。** 名字相同不代表职责相同。
2. **Session 的职责决定它的形状。** 它可以只是身份，也可以兼做档案或运行入口，但没有统一答案。
3. **投影、会话树、输入账本都是为解决特定问题。** 它们不是默认配置，只有对应的问题出现时才值得引入。
4. **多执行者有两种基本组织方式。** 同会话成员和独立子会话，选哪种由产品决定。
