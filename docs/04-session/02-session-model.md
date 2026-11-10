# session：一段对话的归属与生命周期

要回答问题：

- 对话环境如何？信息资料如何管理？设置如何管理？
- 如何管理历史记录？如何恢复对话？
- 如何管理主、子agent？
- 子 agent 的身份和它做过的事存在哪？
- 工具状态/后台工具如何存储记录？
- 用户消息如何给到会话，交由系统处理。

## 对象和职责

一个会话，使用主从agent架构，主 agent 只有一个，子 agent 可以有多个。Agent 由三部分组成：

- 身份：id、主还是子、上级是谁、名字、摘要；
- 事件流：这个 agent 说过什么、调用过什么、结果是什么；
- 可选运行时：AgentRuntime，子 agent 休眠时为空。

AgentRuntime 是 Agent 的活体。它持有这个 agent 的配置、权限、上下文管理器、待投递队列、当前 Run 的取消令牌（按“停”时打断执行的信号）和运行状态。Agent 休眠时，AgentRuntime 被销毁，身份和事件流保留；下次派活时再从事件流重建上下文。

Run、Loop、Step 描述一次执行的三层：

- Run：从一条输入被接受到本轮落定的完整过程；
- Loop：Run 里的连续决策，循环做“组装上下文、问模型、执行工具、回填结果”；
- Step：Loop 的一次迭代，一次模型调用加它要求的工具批次（一次模型调用要求的一组工具）。

```mermaid
flowchart TB
    sm["SessionManager<br/>会话注册表"]
    s["Session<br/>会话"]
    m["Agent: main<br/>主 agent"]
    a["Agent: sub<br/>子 agent"]
    ms["AgentEventLog: main"]
    as["AgentEventLog: sub"]
    mr["AgentRuntime: main<br/>常驻"]
    ar["AgentRuntime: sub<br/>可休眠"]
    run["Run / Loop / Step"]

    sm --> s
    s --> m
    s --> a
    m --> ms
    a --> as
    m -.-> mr
    a -.-> ar
    mr --> run
    ar --> run
```

三个最小类型如下。`Session` 只放归属和生死相关的字段；`AgentEntry` 是成员表里的一行；`AgentRuntime` 是运行期状态。

```rust
pub struct Session {
    pub id: String,
    pub workspace: Option<String>,
    pub(crate) main_agent: AgentEntry,
    pub(crate) sub_agents: Arc<DashMap<String, AgentEntry>>,
    pub session_cancel: CancellationToken,
    event_tx: broadcast::Sender<AgentEvent>,
    pub(crate) exec: ExecContext,
}
```

```rust
pub(crate) struct AgentEntry {
    pub runtime: Option<Arc<Mutex<AgentRuntime>>>,
    pub name: String,
    pub summary: String,
    pub status: AgentLifecycle,
    pub last_active: Instant,
}
```

```rust
pub struct AgentRuntime {
    pub config: AgentConfig,
    pub permission: Arc<Mutex<PermissionEngine>>,
    pub context_manager: Arc<Mutex<ContextManager>>,
    pub state: RunState,
    pub pending: VecDeque<PendingMessage>,
    pub cancel: CancellationToken,
    pub session_cancel: CancellationToken,
}
```

Session 用 `main_agent` 和 `sub_agents` 两个字段区分主/子成员，休眠成员也留在自己的字段里；对外的 `SessionRoster` 同样用 `main_agent` 和 `sub_agents` 分开，客户端直接按字段显示。

状态归属如下：

| 状态               | 归谁                          | 是否落盘                       |
| ------------------ | ----------------------------- | ------------------------------ |
| 会话 id、workspace | Session                       | 是                             |
| 成员表             | Session                       | 是                             |
| 主对话消息         | main 的 AgentEventLog           | 是                             |
| 子 agent 消息      | sub 的 AgentEventLog            | 是                             |
| Agent 配置         | Agent 身份                    | 是                             |
| 上下文窗口         | AgentRuntime / ContextManager | 否，从事件日志算出来           |
| 待投递队列         | AgentRuntime                  | 入队和领取事件落盘，顺序在内存 |
| 当前 Run 状态      | AgentRuntime / Run            | 否，运行态                     |
| 后台任务登记       | Session 的任务登记            | 是                             |
| 文件快照、大结果   | Session 数据目录              | 是                             |
| 界面看到的当前状态 | SessionView                   | 否，可从事实重建               |

## 建立、休眠、恢复、销毁

Session 创建时分配 id 和 main 身份，并写入 `session_meta`，里面是工作目录和主 agent 配置。列表里的会话行要等第一条用户消息才建立；空会话不会出现在列表里。

Session 活跃时，main 的 AgentRuntime 在内存里，子 agent 按需创建。没有活跃 Run、没有等待输入时，Session 可以冷却：把 AgentRuntime 从内存里卸掉，保留数据库里的事件流、成员登记和任务登记。下次打开会话时，再从这些事实重建 main 的运行时，子 agent 以休眠态恢复。

销毁 Session 时，先取消会话级令牌，再取消各成员当前 Run 的令牌，停止后台进程，清理事件流、成员登记、任务登记和会话数据目录。

```mermaid
flowchart LR
    subgraph session["Session"]
        s_active["Active<br/>活跃"]
        s_cold["Cold<br/>冷却"]
        s_dead["Destroyed<br/>已销毁"]
        s_active -->|空闲且没有 Run| s_cold
        s_cold -->|打开会话| s_active
        s_active -->|销毁| s_dead
        s_cold -->|销毁| s_dead
    end

    subgraph agent["Agent"]
        a_active["Active<br/>活跃"]
        a_idle["Idle<br/>待机"]
        a_hib["Hibernated<br/>休眠"]
        a_rel["Released<br/>已释放"]
        a_active -->|本轮结束| a_idle
        a_idle -->|再派活| a_active
        a_idle -->|空闲超时| a_hib
        a_hib -->|派活，从事件流重建| a_active
        a_active -->|释放| a_rel
        a_hib -->|释放| a_rel
    end

    subgraph run["Run"]
        r_idle["Idle<br/>空闲"]
        r_running["Running<br/>运行中"]
        r_wait["WaitingApproval<br/>等待用户确认"]
        r_done["Settled / Cancelled / Error<br/>已落定 / 已取消 / 出错"]
        r_idle -->|收到输入| r_running
        r_running -->|等待确认| r_wait
        r_wait -->|批准| r_running
        r_running -->|队列空且不再要工具| r_done
    end
```

主 agent 跟 Session 同生共死。Session 冷却时，main 的 AgentRuntime 也可以卸载；Session 重新打开时，再从 `session_meta` 和事件流重建。主 agent 只有冷却和销毁两种退出方式。

子 agent 由 main 派发或 fork 出来，派发深度限制在一层。子 agent 干完一轮回到 Idle；空闲超时后进入 Hibernated，AgentRuntime 被销毁；再次派活时从它自己的事件流重建上下文，回到 Active；明确释放后，身份、成员行和事件流一起删除。

子 agent 休眠时，它名下的后台任务继续由 Session 的任务登记托管，完成后按 `agent_id` 唤醒对应的子 agent（从事件流重建运行时）。

主 agent 管理子 agent 的动作有：`spawn_agent` 派发新任务，`fork_current` 把当前执行转到后台，`send_to_sub_agent` 追加指令，`task_terminate` 中止当前任务，`release_agent` 删除成员；子 agent 通过 `send_to_main` 向主 agent 汇报。`roster` 从成员表和任务登记生成当前执行单元列表。

一个 Agent 同一时间只有一个 Run。Run 在空闲时收到输入就开始，忙时输入进入队列，等安全边界再处理。Run 在模型不再要工具、并且“等本轮结束”的队列为空时落定。

取消分四级：Session 销毁取消全部；Agent 停止取消当前 Run；当前 Run 取消只停这一轮；工具取消只停当前工具调用。

进程崩溃后，下次打开会话会从事件流恢复事实，并把停在半轮的地方标成中断。用户按停只影响当前 Run；子 agent 休眠只销毁运行时；Session 冷却只移出内存；Session 销毁才清理所有事实和附属数据。

## 环境、资料和设置

Session 绑定一个 workspace，实际执行目录来自主 agent 的 `AgentConfig.working_dir`。环境是每一步组装出来的：ContextManager 采集 git 分支、脏文件、IDE 上下文（`UserContext`）和本地环境信息，拼进这次模型输入。环境变化只影响当前上下文，不写进事件流。

资料按归属分成三类：

- 用户上传的附件在 `start_chat` 时复制到 `sessions/<id>/uploads/`，消息里保存路径；
- 项目说明书 `AGENTS.md`（项目里的规则文件）从工作目录加载，ContextManager 在 AgentRuntime 的首个 step 缓存；
- 知识库文档归全局知识库，通过 `document_*` 工具访问。

大工具输出写到会话的 `sessions/<id>/tools/`，编辑快照写到 `sessions/<id>/snapshots/`；后台命令输出写到 `sessions/<id>/agents/<agent_id>/tools/`。

设置放在两层：

- `AgentConfig` 保存模型、思考档位、工具白名单、工作目录和上下文策略，随 `session_meta` 持久化；`set_model` 和 `set_thinking` 追加一条新的 `session_meta`。
- 权限规则在 `AgentRuntime` 的 `PermissionEngine` 里；模型路由、全局上下文策略和工具表由 `ExecContext` 注入。

每个 Turn 开始时，AgentRuntime 根据当时的 `AgentConfig` 和模型路由生成一份完整的 `ProviderConfig`；Provider、模型、温度和 thinking 在当前 Turn 内固定。运行中的修改先写入 `AgentConfig`，从下一个 Turn 开始生效。

| 内容                       | 归属                  | 存放位置                           |
| -------------------------- | --------------------- | ---------------------------------- |
| workspace 和 working_dir   | Session / AgentConfig | 会话元数据和运行配置               |
| 用户附件                   | Session               | `sessions/<id>/uploads/`         |
| 项目说明书                 | 工作区                | `AGENTS.md` / `.wem/AGENTS.md` |
| 知识库资料                 | 全局知识库            | `SqliteStore`                    |
| 模型、思考档位、工具白名单 | AgentConfig           | `session_meta`                   |
| 权限规则                   | AgentRuntime          | `PermissionEngine`               |
| 环境快照                   | ContextManager        | 内存，随 step 组装                 |

## 一条消息怎么走

用户输入先到 Session。Session 用请求里的 `request_id` 做幂等检查，把图片附件复制进会话目录，把文本和附件路径拼成一条 `Message`，再决定这条消息交给哪个 Agent。默认交给 main。

接着进入 main 的 AgentRuntime。它看当前有没有 Run：空闲就起一轮，忙就把消息放进队列，等下一个安全边界。新一轮开始时从 `AgentConfig` 和模型路由生成 `ProviderConfig`。实际执行目录来自 `working_dir`。

```mermaid
flowchart LR
    u["用户输入"] --> s["Session<br/>校验并路由"]
    s --> d["main 的 AgentRuntime<br/>空闲起 Run，忙入队"]
    d --> l["Loop<br/>组装 / 问模型 / 执行工具"]
    l --> ms["main 的 AgentEventLog"]
    ms --> v["SessionView<br/>当前状态"]
    v --> ui["界面"]

    l -.->|派发| sub["sub 的 AgentRuntime"]
    sub --> ss["sub 的 AgentEventLog"]
    ss -.->|汇报结果| ms
```

Loop 每一步先让 ContextManager 组装系统提示、这个 agent 视角下的历史、环境信息和工具声明，再调模型。模型要工具时，执行工具并把结果写回事件日志；模型不再要工具时，Run 看队列是否为空，空了就落定。

子 agent 的输入来自 main。它有自己的 AgentRuntime 和 AgentEventLog，完整过程留在自己的日志里；完成后向 main 发一条带 `agent_id` 的汇报，main 的主对话只看到这条汇报。

主 agent 正在跑长任务、用户又有新问题时，可以 fork：把当前执行转到后台子 agent，前台 main 回到空闲，继续接用户输入。用户看到的仍然是同一条对话。

## 工具、App 与后台对象

工具实现放在进程级 `ToolRegistry`，由所有会话共享。注册表按 App 归组 operation；每个 Agent 在每个 Step 根据工具策略和主/子角色解析出自己的 `AgentToolSet`。模型可以先用 `app_list / app_get` 了解能力包状态，但真正调用的仍是进入当前工具集的 operation。

一次工具调用由执行链现场构造 `ToolContext`，带上 `session_id`、`agent_id`、`working_dir`、本轮取消令牌和会话级取消令牌。调用结束后，`ToolContext` 不保留。

文件读取追踪按 `(session_id, agent_id)` 记录，用来保证 `apply_patch` 前这个 Agent 确实读过目标文件。编辑快照按会话存放在 `sessions/<id>/snapshots/`。

子 Agent 是会话域的一等对象，由成员表和事件流管理；`TaskRegistry` 只为它登记统一的观察、输出、停止和通知入口。其它长期对象按会话登记在 `TaskRegistry`：

```text
后台命令
持久进程
子 Agent
未来 App 复杂对象
```

每条登记行有 id、所属 Agent、开放 kind、状态、进度、输出源、停止入口和可选 `state_ref`。`task_list` 可按 App 过滤，`task_output` 和 `task_terminate` 按当前 Agent 过滤。

| 执行单元 | 登记 | 输出 |
|---|---|---|
| 后台命令 | `TaskRegistry` + `background_tasks` | `sessions/<id>/agents/<agent_id>/tools/bg-<id>.txt` |
| 持久进程 | `TaskRegistry` + `ExecManager` | 进程内存缓冲，按需读取 |
| 子 Agent | `TaskRegistry` + `agents` 表 | 子 Agent 事件流 |
| App 复杂对象 | 当前仅内存 `TaskRegistry`；持久化待真实 App 需求出现 | App 声明的 `TaskOutputSource` |

索引图、浏览器会话、构建图等领域状态由 App 自己存储，登记行里的 `state_ref` 只是指向这份私有状态的线索。当前没有通用 App 对象持久表；等第一个真实复杂 App 出现再设计。

任务完成时，`TaskRegistry` 发出带目标 Agent 的通知，按 `session_id` 找到会话并唤醒任务发起者。子 Agent 休眠只销毁运行时，任务登记仍在。Session 销毁会取消执行、清理任务登记，并删除会话数据目录；App 私有状态是否保留由对应 App 决定。
## 记录、恢复和界面

主事件流的键是会话 id，子 agent 事件流的键是 agent id。一条事件流里只放需要恢复的事实，流内用 `seq` 保持顺序；不同流之间以时间戳和 `agent_id` 区分，全序只在单条流内成立。

打开会话时，`SessionManager` 先读最后一条 `session_meta`，恢复工作目录和主 agent 配置；再从 main 的事件流还原消息窗口（这一步要发给模型的材料）；然后从 `agents` 表把子 agent 以休眠态放回成员表；未领取的排队输入重新投递；停在半轮的执行标成中断。

| 事件                 | 记什么                                   |
| -------------------- | ---------------------------------------- |
| `session_meta`     | 工作目录和主 agent 配置                  |
| `message`          | 用户、助手、工具结果和子 agent 汇报      |
| `compact_boundary` | 压缩（把较早消息折成摘要）摘要和遮蔽范围 |
| `cleared`          | 清空边界                                 |
| `input_queued`     | 忙碌时输入入队                           |
| `input_claimed`    | 输入被消费或主动撤销                     |
| `task_forked`      | fork 型长执行单元出生                    |
| `task_settled`     | 长执行单元落定                           |
| `rewound`          | 对话回退边界与本次使用的编辑快照         |

AgentEvent 是运行中的实时事件，比如文字增量、思考片段、工具进度和阶段变化。这些只走实时通道，事实以事件日志为准；断线后重新取一次当前状态即可。

ContextManager 从事件日志生成上下文窗口。遇到 `compact_boundary`，跳过被摘要遮住的段，把摘要放在头部；遇到 `cleared`，从这里重新开始；其余消息按 `seq` 保留。压缩只能落在 `tool_use` 和 `tool_result` 配对完整的边界上，否则 Anthropic 系端点会拒收。

历史浏览和检索走 `AgentEventLog` 的 `messages` / `search`。对话回退会把一条 `Rewound` 边界写进日志，文件正文由 `SnapshotStore` 恢复；物理事件保留，当前有效历史从回退边界之后继续。

忙碌输入先写 `input_queued`，进入 AgentRuntime 的内存队列；被消费或撤销时写 `input_claimed`。打开会话时，已排队但没有领取的输入会重新投递，避免崩溃后静默丢失。

客户端从 SessionView 读当前状态。SessionView 由事件日志、成员表和任务登记算出来，包含消息、成员、运行状态、队列、待确认事项和任务。初次连接发 SessionSnapshot，之后发 SessionDelta；事件日志是事实来源，SessionView 负责显示。

## 名字

| 概念           | 名字                        | 职责                               |
| -------------- | --------------------------- | ---------------------------------- |
| 一段对话       | Session / SessionId         | 归属、成员和生命周期               |
| 会话注册表     | SessionManager              | 建立、打开、冷却和销毁会话         |
| 逻辑参与者     | Agent / AgentId / AgentKind | 主 agent 或子 agent 的身份         |
| 成员表的一行   | AgentEntry                  | 身份、状态和可选运行时             |
| Agent 的活体   | AgentRuntime                | 配置、上下文、队列、取消和运行状态 |
| Agent 的事件日志 | AgentEventLog                 | 只追加的事实事件                   |
| 事实事件       | SessionEvent                | 需要恢复的消息、输入和任务边界     |
| 实时事件       | AgentEvent                  | 只在运行中推送的事件               |
| 一次运转       | Run / RunState              | 一轮从开始到落定                   |
| 一次循环       | AgentLoop                   | 组装、模型、工具和回填             |
| 一次迭代       | Step                        | 一次模型调用和它的工具批次         |
| 当前状态       | SessionView                 | 给界面读取的投影                   |
| 整份状态       | SessionSnapshot             | 初次连接时的完整状态               |
| 增量状态       | SessionDelta                | 后续只发生变化的补丁               |

Agent 是逻辑身份，AgentEntry 是成员表里的一行，AgentRuntime 是这个身份的活体。AgentLifecycle 管成员生命周期，RunState 管执行状态。事件日志统一叫 AgentEventLog，里面装 SessionEvent；AgentEvent 专指实时事件。
