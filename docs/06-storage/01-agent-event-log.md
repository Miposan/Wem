# 会话历史与 Agent 事件日志

先看一个场景。你打开昨天的会话，界面上显示一条主线对话；这轮任务里曾经派过一个子 Agent，它读过文件、改过代码，最后向主 Agent 汇报；后来你又把对话 rewind 到中间某个点。

这三件事背后是两层关系：界面上的主会话历史和子 Agent 执行历史都是当前视图；数据库里的 Agent 事件日志是生成这些视图的事实账本。

## 会话历史与事件日志的边界

**会话历史**是当前有效消息视图：某个 Agent 此刻应该看到的用户消息、助手回复、工具结果和系统通知。它是重放出来的投影，会跟随压缩、清空和 rewind 变化。

**Agent 事件日志**是这个 Agent 的 append-only 事实账本：出生配置、消息、输入账本、压缩边界、任务边界和 rewind 边界都在里面。它回答“发生过什么”，不因为界面换一个视图而被改写。

| 关注点 | 会话历史 | Agent 事件日志 |
|---|---|---|
| 性质 | 当前有效视图 | append-only 事实账本 |
| 权威性 | 派生结果 | 唯一真相 |
| 内容 | 模型和界面此刻看到的消息 | 消息、配置、输入账本、压缩、清空、任务与 rewind 边界 |
| rewind 后 | 被遮蔽的消息不再显示 | 物理行仍保留，另追加 `Rewound` |
| 压缩后 | 旧段换成摘要和保留尾部 | 原始消息仍保留 |
| 存储形状 | 内存里的消息窗口 / `SessionView` | `session_events` 表 |

```mermaid
flowchart LR
    session["Session<br/>组织边界"]
    main_log["main AgentEventLog<br/>key = session_id"]
    sub_log["sub AgentEventLog<br/>key = agent_id"]

    main_log --> main_history["主会话历史<br/>用户默认看到"]
    sub_log --> sub_history["子 Agent 执行历史<br/>观察视图或任务输出"]

    main_history --> view["SessionView"]
    sub_log -.->|汇报摘要| main_log

    session --> main_log
    session --> sub_log
```

主 Agent 和子 Agent 各有一份事件日志。主会话历史默认只从主 Agent 日志派生；子 Agent 的完整执行过程留在子 Agent 日志里，主日志只收到汇报摘要。因此“会话历史”在没有特别说明时指主 Agent 的当前有效视图；要看子 Agent 做过什么，必须按它的 agent id 读取自己的日志。

操作历史也在这份日志里。模型发起的工具调用是 `Message.content` 里的 `ToolUse`，工具执行结果是 `ToolResult`；后台命令和子 Agent 的运行状态另有登记表，日志保存的是对话可恢复的事实。

下面按“事件日志存什么 → 怎么重放成历史 → 什么时候写 → 崩溃后怎么恢复”的顺序讲。

## 存储全景

会话的核心是 `session_events` 事件日志。主 Agent 的日志键是会话 id，子 Agent 的日志键是自己的 agent id。它们共用一张表，但各自重放，互不混写。

```mermaid
flowchart LR
    main["main AgentEventLog<br/>key = session_id"] --> events["session_events<br/>append-only"]
    sub["sub AgentEventLog<br/>key = agent_id"] --> events

    events --> derive["重放投影<br/>消息窗口 / 当前配置"]
    derive --> runtime["AgentRuntime<br/>ContextManager"]

    events -.->|派生索引| sessions
    agents["agents<br/>子 Agent 登记"]
    background["background_tasks<br/>后台命令登记"]
    data["sessions/&lt;id&gt;/<br/>快照与大输出"]
```

事件日志是唯一真相。索引行和登记表服务查询与恢复，能从日志或运行期状态重建的内容不另立权威。

## 事件日志的形状

一张表，一行一个事实：

```sql
CREATE TABLE session_events (
    session_id TEXT NOT NULL,
    seq        INTEGER NOT NULL,
    type       TEXT NOT NULL,
    actor      TEXT,
    data       TEXT NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (session_id, seq)
);
```

`session_id` 这一列在这里的实际含义是日志键：主会话放会话 id，子 Agent 放 agent id。`seq` 只保证同一个键内单调递增。它是物理写入顺序，用来定位事实；当前对话的逻辑顺序由重放规则决定，rewind 之后两者不必相同。

事件类型一共九个：

| type | 记录什么 |
|---|---|
| `session_meta` | 工作目录与主 Agent 配置 |
| `message` | 用户、助手、工具结果、系统通知等消息 |
| `compact_boundary` | 压缩摘要与特意保留的尾部 |
| `cleared` | 清空边界 |
| `input_queued` | 忙碌输入入队 |
| `input_claimed` | 排队输入被消费或撤销 |
| `task_forked` | fork 型执行单元出生 |
| `task_settled` | fork 型执行单元落定 |
| `rewound` | rewind 发生后的边界事实 |

`actor` 只在行级记录“谁做的”，消息载荷里不再重复一份。`data` 是事件自己的 JSON 形状，`created_at` 给列表、审计和快照绑定使用。

## 创建、配置与索引行

创建会话时，内核立刻写入第一条 `session_meta`。这条日志是配置的持久真相：出生写一条，修改模型、温度、工具白名单等配置时继续追加，恢复时取最后一条。rewind 只改变对话投影，不把配置退回旧值。

`sessions` 表是列表页索引，不在创建时立刻落行。首条用户消息到达时才物化：

```text
session_events: Meta → Message(user)
                         ↓
sessions:       插入 id / workspace / title / message_count / created_at
```

这样，打开又马上关掉的空会话不会污染列表；但配置日志已经在，后续继续聊时不会丢配置。如果进程在首条用户消息后、索引行写入前崩溃，装载时发现有日志但没有索引行，会按孤儿会话补物化。

## 重放：从事实到当前上下文

恢复会话时，内核按 `seq` 读取日志，重放出模型下一步要看的消息窗口：

1. `message` 进入窗口；
2. `compact_boundary` 用摘要替换被遮蔽的旧段，并接上保留尾部；
3. `cleared` 清空此前消息；
4. `rewound` 把视图折回目标边界，再继续应用之后的新事实。

```mermaid
flowchart LR
    rows["物理日志<br/>seq 1..N"] --> scan["顺序扫描"]
    scan --> message["Message<br/>追加"]
    scan --> compact["CompactBoundary<br/>摘要 + 保留尾部"]
    scan --> clear["Cleared<br/>清空"]
    scan --> rewind["Rewound<br/>折回目标边界"]
    message --> view["当前消息窗口"]
    compact --> view
    clear --> view
    rewind --> view
```

压缩和 rewind 都不改旧行。区别是语义不同：

- 压缩表示“旧内容太长，换一份摘要继续”；
- rewind 表示“用户放弃后续走向，从旧边界继续”。

因此，压缩前的原文仍在物理日志里，可审计；但它不再进入当前上下文。历史浏览和搜索跟随 `cleared` 与 `rewound`，不会把已放弃的内容当成当前对话找回来。

## 写入路径

循环层不直接碰数据库。会话装配时注入 `PersistFn`：

```mermaid
flowchart LR
    loop["AgentLoop / 工具执行"] --> persist["PersistFn"]
    persist --> main["主日志<br/>首条用户消息触发物化"]
    persist --> sub["子 Agent 日志<br/>直接追加"]
    main --> db["session_events"]
    sub --> db
```

主会话与子 Agent 各有自己的持久化回调。主会话回调负责“首条用户消息时补索引行”；子 Agent 回调只追加自己的日志，不进入会话索引。所有事实写入都走这条路径，测试时可以把回调替换成内存收集器。

## 事件日志外的持久数据

有些数据与对话相关，但不适合塞进事件日志。

| 数据 | 位置 | 原因 |
|---|---|---|
| 会话列表字段 | `sessions` | 列表要按时间和工作区快速过滤 |
| 子 Agent 登记 | `agents` | 生命周期与成员状态是运行期查询面 |
| 后台命令登记 | `background_tasks` | 哑进程没有对话日志，只需要登记与收尾 |
| 未来 App 领域状态 | App 自己的存储 | 当前没有通用任务表；等真实复杂 App 出现再定义持久边界 |
| 编辑快照 | `sessions/<id>/snapshots/` | 文件字节不适合作为消息 JSON 保存 |
| 大工具输出 | 会话数据目录 | 日志里保留摘要与文件指引 |

当前没有通用 App 复杂对象登记表。`TaskRegistry` 中的 `state_ref` 只是运行期引用，指向 App 自己的存储；索引图、浏览器 tab、cookie、构建依赖图都不是会话事件日志的内容。等第一个真实复杂 App 出现，再根据它的恢复需求设计专用或通用持久层。
工具结果会先落成文件，再在事件日志里写一条截断后的消息。这样日志仍然记录“这个结果发生过”，但不会被几十 KB 的编译输出撑爆。

## 恢复与中断收尾

daemon 冷启动时不预载任何会话。客户端请求某个会话时才装载：

```mermaid
sequenceDiagram
    participant C as Client
    participant M as SessionManager
    participant L as AgentEventLog
    participant R as AgentRuntime

    C->>M: 打开会话
    M->>L: 读取最后 Meta 与事件
    L-->>M: 配置 + 重放消息窗口
    M->>R: 注入配置与窗口
    R-->>C: 当前会话视图
```

启动时还会做一遍中断收尾：末尾存在未回复的用户消息、未配对的工具调用，或登记表里仍有 `running` 的后台实体，就标记为 interrupted。`background_tasks` 和 `agents` 遵循这条规则。重建的是对话事实和控制面登记，不重建已消失的进程现场；环境快照、hook 注入和记忆检索在下一步组装上下文时重新采集。

这就是 Agent 事件日志的完整闭环：日志保留事实，投影决定当前上下文，索引和登记表服务查询，快照与输出文件承载大块数据。
