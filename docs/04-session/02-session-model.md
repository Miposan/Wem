# Session：一个工作目录下的一段对话

会话（Session）是某一目录下指定的对话空间。它用会话 id 标识自己，记录自己属于哪个 workspace，并组织这段对话里的主 Agent、子 Agent、消息历史和长任务。

例如，用户在 `C:\repo\demo` 新建一个会话，要求 Agent 修改代码、运行测试。主 Agent 可以派一个子 Agent 检查另一部分代码，也可以把耗时命令转入后台。用户关掉客户端，第二天重新打开同一会话时，对话、子 Agent 身份和工具编辑快照仍然存在，可以继续工作或撤销文件修改；已经中断的 Run 不会在后台自动重跑。

同一工作目录可以有多段 Session。它们分开保存对话、配置、排队输入和任务登记，但使用真实的同一份工作区文件。一个 Session 修改了 `src/main.rs`，其他 Session 下次读取时看到的也是修改后的文件。

从结构上看，一个 Session 包含四类内容：

1. 会话身份：`id`、`workspace` 和主 Agent 的持久历史键。
2. Agent 成员：一个主 Agent，以及若干可休眠、可释放的子 Agent。
3. 执行资源：本会话内各 Agent 使用的工具实例、后台命令和文件追踪。
4. 持久事实：消息历史、Agent 配置、排队输入、任务登记以及附件和快照文件。

这里的“包含”指归属关系。后两类不一定都直接挂在 `Session` 结构体字段上，而是通过 session id、agent id 和会话数据目录与它关联；只要 Session 被销毁，这些资源和事实就必须一起处理。

这四类内容的变化速度不同。身份和配置会跨越多次 Run；成员和事件流需要跨越子 Agent 的休眠；任务和进程需要在一次 Run 结束后继续存在；消息历史和附件则要跨越 daemon 重启。Session 的作用，是把这些不同寿命的状态放进同一个可装载、可关闭的边界里。如果所有东西都塞进某个 AgentRuntime，Runtime 一旦被销毁，成员身份和仍在运行的任务就会失去归属；如果只有一张任务表，又没有 Session 边界，关闭一段对话时就无法判断哪些进程和消息应该一起停下。

## 1. Session 是什么、包含什么

```mermaid
flowchart TB
    manager["SessionManager<br/>创建、装载、冷却、销毁"]
    session["Session<br/>对话身份与生命周期边界"]
    main["AgentEntry<br/>主 Agent"]
    sub["AgentEntry<br/>子 Agent"]
    main_runtime["AgentRuntime<br/>主 Agent 执行现场"]
    sub_runtime["AgentRuntime<br/>子 Agent 执行现场"]
    execution["ExecutionResources<br/>任务、进程、后台、文件追踪"]
    deps["SessionDeps<br/>数据库、模型、App、Hooks、统计"]
    main_log["AgentMessageLog<br/>main-{session_id}"]
    sub_log["AgentMessageLog<br/>agent_id"]

    manager --> session
    session --> main
    session --> sub
    main --> main_runtime
    sub -.->|"有运行时"| sub_runtime
    session --> execution
    session --> deps
    main -.->|"按持久键关联"| main_log
    sub -.->|"按 agent_id 关联"| sub_log
```

代码里的 `Session` 是会话在内存中的代表。下面只列与整体模型直接相关的字段：

```rust
pub struct Session {
    pub id: String,
    pub workspace: Option<String>,
    pub(crate) main_agent: AgentEntry,
    pub(crate) sub_agents: Arc<DashMap<String, Arc<Mutex<AgentEntry>>>>,
    pub(crate) execution: Arc<ExecutionResources>,
    pub(crate) deps: SessionDeps,
    // 关闭门：工作租约、活动计数和 closing 标志（见 5.2）
    lifecycle: Arc<RwLock<()>>,
    active_work: Arc<AtomicUsize>,
    closing: AtomicBool,
    // 会话级取消令牌：销毁时取消本会话全部 agent 的后台维护任务
    session_cancel: CancellationToken,
}
```

`id` 是会话的唯一身份。`workspace` 表示会话属于哪个项目；全局助手的 workspace 为空。主 Agent 的消息历史键由 `id` 推导为 `main-{session_id}`；子 Agent 直接使用自己的 agent id 作为历史键。

`main_agent` 和 `sub_agents` 共同组成会话成员表。主 Agent 固定存在，子 Agent 按需创建。成员组织由 Session 管理：查找成员、扫描空闲成员、取消子 Agent、会话销毁时统一取消，都从这里开始。

`execution` 是本会话独占的运行资源，包括任务登记、后台命令和文件追踪。`deps` 是装配 Session 时注入的共享服务，包括数据库、模型注册表、App 目录、Hooks 和统计。

这里把 `main_agent` 单独放一个字段，而不是把所有成员都塞进一个 map，有两个直接原因：主 Agent 必须有 Runtime，并且是普通用户输入的默认接收者；代码需要在不查表、不判断名字的情况下找到它。子 Agent 才需要按需增删、休眠和释放，所以放入 `sub_agents`。两者最终仍然用同一套 `AgentEntry` 描述，区别只在于成员的组织方式。

`execution` 和 `deps` 也不应合成一个“大上下文”。`execution` 里的任务、进程和文件追踪属于当前 Session，Session 消失后它们也必须停止；`deps` 里的数据库、模型注册表和 App 目录是多个 Session 共享的服务。前者回答“这段对话占用了什么”，后者回答“这段对话从哪里取得公共服务”。把两者混在一起，装载一个 Session 时就会很难划清哪些资源应该新建、哪些句柄可以直接复用。

一个会话里可能同时有多个 Agent 在干活：主 Agent 回话，旁边的子 Agent 各跑各的任务，各自往外冒事件（新生成的文字、工具跑到哪一步）。客户端可能同时看两个：主对话加一个子 Agent 的观察视图。

所以每个 Agent 有自己的事件频道，只有订阅它的人才收它的事件。订阅时用 `agent_stream(agent_id)` 找到对应那条，客户端订阅哪个 Agent 就只收哪个，主对话的文字不会混进子 Agent 的视图。频道挂在各自的成员身份（`AgentEntry`）里，主 Agent 和子 Agent 在这一点上完全一样。

## 2. Session、Agent 和 Runtime 如何分工

### 2.1 Session 是对话边界

围绕一次会话有两个角色，职责不同。

`SessionManager` 负责“有哪些会话”以及“怎样把会话装进来”。装配会话需要数据库、模型清单、Hooks、统计这些服务；它们被所有会话共用，不属于某一次对话，因此由管理器持有，并在装配时注入。

Session 负责"这段对话内部发生的事情"：给成员派发任务、发起一轮运行、收尾。这些动作只影响本会话。如果交给管理器，管理器就必须了解每个会话的内部状态；任何一处执行逻辑都要先找到会话，再改动它的字段，Session 的状态也失去了唯一的归属。

### 2.2 AgentEntry 是成员身份

Agent 分为主 Agent 和子 Agent：

- 主 Agent 是本段对话的默认执行者，跟随 Session 建立和销毁。
- 子 Agent 由主 Agent 派出，承担独立任务，拥有自己的消息历史和运行上下文。

`AgentEntry` 保存成员身份，Runtime 只在成员实际可执行时存在：

```rust
pub(crate) struct AgentEntry {
    pub runtime: Option<Arc<Mutex<AgentRuntime>>>,
    pub name: String,
    pub summary: String,
    pub event_tx: AgentEventStream,
    pub last_active: Instant,
    pub run: Option<RunHandle>,
    pub transition: Option<AgentTransition>,
}
```

`runtime` 为 `Some` 时，成员有一个活着的执行现场。子 Agent 长时间空闲后可以休眠，此时 `runtime` 变成 `None`，但成员身份、名字、摘要和历史仍然存在。再次派活时，从该子 Agent 的消息历史重建 Runtime。

`run` 指向当前 Run 的等待句柄。取消和释放成员时，操作会等待这个 Run 真正退出，再提交新的成员状态。`transition` 标记正在执行的关闭动作；这个窗口内不再接收新任务。

客户端看到的三态是 `AgentMembershipState`：

| 状态           | 含义                                   |
| -------------- | -------------------------------------- |
| `Active`     | 成员正在执行，或有待执行的 Run         |
| `Idle`       | 成员保留 Runtime，当前没有 Run         |
| `Hibernated` | 成员保留身份和消息历史，Runtime 已释放 |

成员是否处于 `Active` 或 `Idle` 由 Runtime 状态派生；`Hibernated` 由成员没有 Runtime 派生。释放成员会直接移出成员表，历史保留为归档。

`AgentEntry` 存在的核心原因，是“成员是谁”必须比“成员现在有没有在跑”活得更久。子 Agent 休眠后，用户仍然需要看到它的名字、摘要和历史，主 Agent 也可能再次给它派活。如果只保留 Runtime，休眠就等于删除成员；如果只保存数据库行，当前 Run 的取消、事件流和运行时句柄又没有地方放。`AgentEntry` 把身份、事件流和当前执行句柄放在同一个成员记录里，Runtime 只负责执行，两种生命周期就能分开。

### 2.3 AgentRuntime 是执行现场

`AgentRuntime` 保存一个 Agent 当前怎样执行：

```rust
pub struct AgentRuntime {
    pub id: String,
    pub kind: AgentKind,
    pub parent: Option<String>,
    pub config: AgentConfig,
    pub permission: Arc<Mutex<PermissionEngine>>,
    pub context_manager: Arc<Mutex<ContextManager>>,
    pub state: AgentRunState,
    pub pending_interaction: Option<PendingInteraction>,
    pub pending: VecDeque<PendingMessage>,
    pub cancel: CancellationToken,
    pub session_cancel: CancellationToken,
}
```

`config` 决定模型、工作目录、工具范围、上下文策略和预算。`permission` 保存本轮生效的权限规则。`context_manager` 根据消息历史和本轮配置组装下一次模型输入。`pending_interaction` 是审批或提问的唯一挂起槽。`pending` 保存忙碌时到达、还没进入对话的输入。`cancel` 取消当前 Run，`session_cancel` 在销毁整个 Session 时取消所有后代任务。

`AgentKind` 区分 `Main` 和 `Sub`。`parent` 记录派发者，主 Agent 的值为 `None`。子 Agent 的 `id` 在会话内唯一，用于消息历史、文件归属、任务登记和事件订阅。

这些字段放在 Runtime，而不是放在 Session，原因是它们都只属于一个 Agent。主 Agent 和子 Agent 可以同时使用不同的模型、上下文、工具范围和队列；把它们放到 Session 上，就必须额外按 agent id 再分一层。Runtime 重建时，配置从 `agents` 恢复，消息历史从 `AgentMessageLog` 恢复，临时输入队列由 `agent_inputs` 恢复。这样“执行现场”可以重建，而“对话归属”不会被一起摧毁。

审批和提问共用一个 `pending_interaction` 槽，是因为客户端同一时刻只能让用户处理一个浮层。如果把它们拆成两个独立字段，就可能出现审批和提问同时挂起、两个客户端浮层争抢输入，或者关闭检查只看到其中一个而误判为空闲。槽里保存具体的枚举值，客户端仍然可以分别渲染审批卡片和问题卡片。

### 2.4 Run、Loop 和 Step

这三个词描述同一次工作的不同层级：

- **Run**：AgentRuntime 接受工作后启动的一次完整执行，从开始一直到完成、失败或取消。
- **Loop**：Run 内反复执行的“组装上下文、请求模型、执行工具”循环。
- **Step**：一次模型调用，以及该次响应要求的全部工具调用。

`AgentRunState` 描述 Run 的执行状态：`Idle`、`Running`、`WaitingForUser`、`Settled`、`Cancelled`、`Error`。`AgentMembershipState` 是客户端读取成员生命周期时的投影，内部不保存第二份状态。

把这三层分开，是为了让不同问题有不同答案。UI 需要知道一次 Run 是否仍在运行，取消操作需要等待 Run 退出；队列需要知道当前是哪一个 Step 结束，才能决定什么时候并入 Steer 消息；模型请求又只需要知道本次 Step 的上下文和工具集合。如果把三者压成一个“当前执行状态”，就无法表达“Run 还在跑，但已经完成第 3 个 Step，正在等工具”，也无法在工具批次边界安全地处理追加输入。

这一层拆分的直接原因是成员会被休眠和唤醒。子 Agent 的身份需要跨 Runtime 存活，后台任务需要跟随 Session 一起关闭，主 Agent 又必须始终作为默认输入入口。将身份、运行现场和会话资源分别放在 `AgentEntry`、`AgentRuntime` 与 `ExecutionResources`，可以让这些生命周期各自变化，同时在 Session 关闭时统一收束。

## 3. Session 怎样运转

Session 不直接生成文本，也不直接执行工具。它做的是三件持续发生的事：把输入送到正确的成员，给执行划定资源和关闭边界，把事实与实时过程分别交给持久层和客户端。真正的模型循环在 AgentLoop 中，真正的工具实现在 App 中；Session 负责让它们围绕同一段对话工作。

```mermaid
sequenceDiagram
    participant C as 客户端
    participant S as Session
    participant A as AgentRuntime
    participant L as AgentLoop
    participant P as Provider
    participant T as Tool / App
    participant H as AgentMessageLog

    C->>S: session.send
    S->>S: 校验会话、request_id 和附件
    S->>A: deliver(Message)
    alt Agent 空闲
        A->>L: 启动 Run
    else Agent 正在执行
        A-->>C: InputQueued
        Note over A,L: Step 边界或本轮结束时取队列
    end

    loop Run 内的每个 Step
        L->>L: 组装 ModelContext
        L->>P: stream_generation
        P-->>L: 文本、思考、工具调用
        opt 模型要求工具
            L->>T: 执行工具
            T-->>L: 工具结果
        end
        L->>H: 写入消息和工具结果
        L-->>C: AgentEvent
    end

    L-->>C: RunSettled
```

### 3.1 输入进入会话

客户端提交的是一条用户消息，其中可以包含文本、图片附件和 `request_id`。Session 完成三件事：

1. 确认消息属于哪个会话。
2. 把附件复制到会话数据目录，并把复制后的路径写入 `Image` 内容块。
3. 把消息交给目标 Agent；普通用户输入默认交给主 Agent。

`request_id` 用于识别客户端重试。客户端重发同一次提交时应继续使用原 id。

附件要复制到 Session 数据目录，而不是只在消息里保存用户选择的原路径。原文件可能被移动、覆盖或删除，历史消息却要在几天后仍然可读；复制后，消息只需要保存稳定的会话内路径。所有输入先经过 Session，也让附件归属、排队输入和消息历史都落在同一个会话 id 下。

### 3.2 Agent 决定立即执行还是排队

消息先进入目标 AgentRuntime。Runtime 处于 `Idle` 时，消息进入新一轮 Run；Runtime 正在执行或等待用户处理审批、提问时，消息写入 `pending`，同时由输入账本记录为待消费输入。

排队消息有两种投递时机：

- `Steer`：在下一个 Step 边界进入上下文，适合追加约束或纠正方向。
- `FollowUp`：等当前 Loop 不再调用工具后继续执行，适合追加任务。

一轮 Loop 结束时，如果 FollowUp 队列非空，当前 Run 会继续处理这些消息；只有队列清空后才发送 `RunSettled`。

`RunSettled` 自带终态（成功、取消、失败），一次 Run 恰好发一条。失败时在它之前还会有一条 `Error`，那条只交代出了什么事，不再兼作收口信号——否则每个客户端都得自己记住“刚才那条 Error 算不算这一轮结束”。

两种投递时机解决的是不同问题。用户在模型已经准备调用工具时说“别改测试文件”，这条消息应该在下一个 Step 前进入上下文，否则模型会先执行错误的工具；用户说“完成后顺手更新文档”，则不应该打断当前的工具批次，等当前 Loop 不再调用工具时再继续。队列保存的是投递时间，不是第二份对话历史；消息真正进入上下文时才会写入 `AgentMessageLog`。

### 3.3 Step 组装完整上下文

模型并不能直接读取 AgentMessageLog。每一步都会生成一份 `ModelContext`，按顺序包含：

1. System Prompt。
2. 当前可用工具声明。
3. 环境信息和临时运行时消息。
4. 从消息历史投影出的有效消息列表。

消息历史保存用户、助手、思考、工具调用和工具结果。`MessageView` 根据压缩、清空和回退边界，从原始消息派生出当前有效消息。`ModelContext` 再把环境、工具定义等本次调用专用的内容放到对应位置。

不能把 System Prompt、工具声明和当前 IDE 状态直接追加到消息历史。它们会随模型、权限、工具列表和编辑器焦点变化，下一次 Step 往往需要重新生成；消息历史则要保留用户和 Agent 已经说过的事实。把两者分开后，同一段对话可以在不同 Step 使用不同环境，同时仍然保持一条可重放的历史。

### 3.4 工具和子 Agent

工具调用在当前 Step 内执行。普通工具的参数和结果作为 `ToolUse`、`ToolResult` 内容块写回消息历史。耗时命令可以转入后台，并通过 TaskRegistry 提供状态、输出和停止入口；后台命令另写 `background_tasks`，重启后能恢复登记，旧 daemon 留下的运行中进程会标记为中断。子 Agent 的 TaskRecord 由成员表现场投影，不另存一份状态。任务完成后的通知回到当前 Session 的主 Agent，完整输出仍通过任务 id 读取。

主 Agent 可以创建子 Agent。创建时 Session 增加一个 `AgentEntry`，子 Agent 获得自己的 agent id、Runtime 和 AgentMessageLog。子 Agent 的执行过程留在自己的消息流中，完成后向主 Agent 发送汇报。

后台命令和子 Agent 都表现为“长任务”，但它们的生命周期来源不同。命令的状态来自进程和输出文件，子 Agent 的状态来自成员 Runtime 和消息历史。TaskRegistry 因此提供统一查询入口，子 Agent 的状态却按需从成员表投影；这样模型查询任务时看到的是同一套结果，系统内部又不需要维护两份会分叉的成员状态。

任务完成后，通知先进入本 Session 的通知队列。自发型通知（例如后台命令完成）在空闲会话中可以唤醒主 Agent，但连续唤醒次数受 `wake_budget` 限制，避免“唤醒 → 启动任务 → 完成 → 再唤醒”的自激循环；用户重新发消息会重置这个预算。约定型通知是事先约定的触发，不消耗这段预算。预算耗尽时通知内容仍会入队，只是不再自动启动新一轮，等工作被其他输入带动时再消费。

### 3.5 实时事件和对话事实分开

执行过程中有两类输出：

- 用户消息、助手消息，以及包含 `ToolUse`、`ToolResult` 内容块的消息，是对话事实，写入 `AgentMessageLog`。
- `AgentEvent` 是实时过程，包括文字增量、思考增量、工具进度和阶段变化，通过该 Agent 的事件流推送给客户端。

客户端首次进入会话时，`session.subscribe` 一次取得 `SessionSnapshot`，并建立 Session 元数据和主 Agent 事件订阅；客户端切换或恢复子 Agent 时再订阅该 Agent，并取得 `AgentSnapshot`。之后接收 `SessionMetadataNotification` 和 `AgentStreamEvent`。每段事实只存一份，实时事件只用于显示正在发生的过程。

这层分离解决的是显示性能和恢复可靠性之间的冲突。逐字输出每秒可能产生很多小事件，全部写入消息表会让一次普通对话产生大量无意义的历史行；反过来，只保留最终消息，客户端又无法在生成过程中逐字显示。快照负责告诉客户端“现在已知的事实是什么”，事件流负责在快照之后补充“正在发生什么”。断线重连时，先拿快照重新建立基线，再继续消费后续事件。

多个客户端可以同时打开同一段 Session。Session 和 Agent 事件流是共享的生产端，每个连接有自己的订阅队列；客户端切换面板不会复制 Session 本身。一个客户端重新订阅时先取快照，不会迫使其他客户端断开，也不会因为某个连接关闭而取消正在执行的 Run。

### 3.6 会话级控制操作

发送消息只是 Session 最常用的操作。Session 还负责下面几类必须围绕整段对话完成的动作：

| 操作                                             | 做什么                                    | 为什么由 Session 承载                                        |
| ------------------------------------------------ | ----------------------------------------- | ------------------------------------------------------------ |
| `abort`                                        | 取消当前 Run，并清掉已经过时的 Steer 输入 | 取消需要同时处理 Runtime、排队输入和后续投递                 |
| `dequeue_input`                                | 从队列取回一条尚未消费的输入              | 队列和输入账本属于同一个会话                                 |
| `clear_conversation`                           | 追加清空边界并清空内存上下文              | 只清内存会在恢复后复活；只写边界会让当前上下文继续携带旧消息 |
| `force_compact`                                | 对当前主 Agent 的历史执行一次压缩         | 压缩会同时改写历史边界和模型上下文                           |
| `rewind_to_snapshot` / `rewind_conversation` | 恢复文件或对话到之前的边界                | 回退必须检查空闲、任务、子 Agent 和工具配对                  |
| `set_model` / `set_thinking`                 | 修改主 Agent 的后续调用配置               | 配置需要同时更新 Runtime 和 `agents` 当前配置              |
| `update_user_context`                          | 更新主 Agent 当前环境里的 IDE 信息        | 环境是主 Agent 下一次组装上下文时的输入                      |
| `resolve_permission`                           | 按 approval id 把审批决定送回对应成员     | 挂起者可能是主 Agent 或子 Agent，不能按“第一个挂起项”猜    |
| `resolve_question`                             | 回答主 Agent 的待处理问题                 | 问题挂起在主 Agent 的交互槽中，答案要与问题 id 对应          |

这些操作的共同点是：它们改变的不是一条普通消息，而是“这段对话接下来怎样运行”。因此它们都需要先取得 Session 的工作租约，并在需要时检查当前是否空闲、有没有排队输入、后台任务或子 Agent。把它们绕开 Session 直接改 Runtime，会让持久事实、内存上下文和客户端状态出现不同步。

只读操作走另一条路径。历史分页读取 `AgentMessageLog`，上下文观察读取 `ContextManager`，搜索和文件浏览分别查询历史索引与工作目录。这些操作不改变 Session 的生命周期，也不会自动启动 Run；客户端可以先观察，再决定是否发送新的输入。

## 4. 保存什么，恢复什么

Session 的持久状态分布在 SQLite 表、会话数据目录和工作区文件中：

| 数据             | 保存位置                   | 用途                                             |
| ---------------- | -------------------------- | ------------------------------------------------ |
| 会话索引         | `sessions`               | 会话列表、标题、workspace、更新时间              |
| Agent 身份与配置 | `agents`                 | 主/子 Agent 的名字、摘要、状态和 `AgentConfig` |
| 消息历史         | `agent_messages`         | 用户、助手、思考、工具调用和工具结果             |
| 历史操作         | `agent_history_ops`      | 清空、压缩、回退和 Run 收尾等边界                |
| 待处理输入       | `agent_inputs`           | 忙时和崩溃恢复期间尚未进入对话的消息             |
| 后台命令         | `background_tasks`       | 后台命令状态、发起 Agent 和结果摘要              |
| 附件与快照       | `sessions/<session_id>/` | 用户上传图片、文件快照和大工具结果               |
| 工作区文件       | `working_dir`            | 实际源码和用户文件                               |

主 Agent 的消息历史键是 `main-{session_id}`，子 Agent 使用自己的 agent id。这样主对话和每个子 Agent 都能独立分页、压缩、回退和恢复。

`agent_messages` 只追加，不通过删除行来表示清空或回退。清空、压缩和回退分别写入 `agent_history_ops` 边界，`MessageView` 再根据这些边界折叠出当前有效历史。这样原始事实仍然可审计，客户端也可以区分“消息曾经存在过”和“它现在是否属于当前模型上下文”。

Run 的完成、取消或失败也会作为历史操作留下终态事实，但它不进入模型消息列表。终态用于恢复后的界面、`AgentSnapshot.last_run` 和审计；下一轮模型不需要看到“上一轮运行状态”这种控制信息。

这张表按“恢复时谁需要读它”划分，而不是按代码对象划分。会话列表和时间信息放 `sessions`，Agent 当前配置和身份放 `agents`，正文消息放 `agent_messages`，历史边界放 `agent_history_ops`，尚未进入对话的输入放 `agent_inputs`。如果把这些内容都塞进一条 JSON，重启后每次只要更新一个状态就要重写整份历史，也无法对消息、任务和附件分别做清理。

Session 装载时按下面的顺序重建：

1. 读取 `sessions` 索引和主 Agent 配置。
2. 处理未完成的 rewind 文件恢复意向。
3. 从 `agent_messages` 和 `agent_history_ops` 计算当前有效消息。
4. 把 `agent_inputs` 中尚未消费的主 Agent 输入转成正式用户消息。
5. 读取后台任务和子 Agent 登记。
6. 创建 Session、主 AgentRuntime，并把子 Agent 以休眠成员放回成员表。
7. 恢复后台任务登记，把旧 daemon 留下的运行中命令标成中断。

装载按 session id 串行化。两个客户端同时打开同一段历史对话时，不会各自创建一份 Runtime，也不会并发重放同一批消息；后来者等待先到的装载完成，再共享同一个 Session。

前四步先恢复“事实”，后三步才建立“现在”。恢复时必须先把历史、回退边界和待处理输入整理成一致的有效消息，再创建 Runtime；否则 Runtime 可能在历史还没对齐时启动，或者把上一次中断的输入再次执行一次。旧的运行进程无法随新 daemon 复活，因此只会恢复它的登记和输出，不会假装它仍然在运行。

```mermaid
flowchart LR
    db["sessions / agents<br/>agent_messages / agent_history_ops<br/>agent_inputs / background_tasks"]
    files["Session 数据目录<br/>附件 / 快照 / 大输出"]
    load["SessionManager::load_session"]
    session["Session + 主 AgentRuntime"]
    members["休眠的 AgentEntry<br/>子 Agent 身份和历史"]
    context["MessageView → ModelContext"]
    snapshot["SessionSnapshot / AgentSnapshot"]
    events["AgentStreamEvent"]
    client["客户端"]

    db --> load
    files --> load
    load --> session
    load --> members
    session --> context
    session --> snapshot
    members --> snapshot
    snapshot --> client
    events --> client
```

已经发送给模型但还没落成消息的文字增量属于运行现场，daemon 重启后不会自动续跑。客户端重新连接后应以新的 `AgentSnapshot` 校准历史；实时事件从快照记录的事件游标之后继续接收。

这里有一个容易误解的边界：Session 恢复的是持久事实，不是 JavaScript 或 Rust 进程里的调用栈。当前 Run 的内存状态、尚未落成消息的增量、已经打开的本地文件句柄和进程管道都属于运行现场，daemon 重启后只能丢弃或标记中断。用户重新发一轮消息时，系统从历史恢复上下文，从配置恢复路由，然后启动一个新的 Run。

## 5. 建立、冷却和销毁

### 5.1 建立

`SessionManager::create_session` 分配会话 id，写入主 Agent 配置，建立会话级取消令牌、事件通道、`ExecutionResources` 和主 AgentRuntime。主 Agent 从这一刻起属于 Session。

新会话只有在第一条用户消息写入消息历史后才写入 `sessions` 列表行。空会话的 id 和主 Agent 配置会保留，但不会出现在正常的历史列表里。

### 5.2 活跃与关闭门

Session 关闭时需要处理一个竞态：用户刚发出一条消息，工作已经进入 Session，但 Runtime 还没来得及切换到 `Running`；与此同时，另一个请求要求卸载 Session。如果卸载流程只看 Runtime 的 `state`，就会误以为会话空闲并把对象移出内存。随后先到的消息继续执行，却已经找不到自己的 Session。

为了避免这种情况，所有会使用 Session 的操作都要先取得一个工作租约。这里的“读租约”是共享的存活许可，与只读访问数据无关：多个 Run、成员操作和维护任务可以同时持有，表示“这段会话正在被使用，先不要拆掉”。冷却或销毁需要的是独占的“写租约”，它必须等所有读租约释放后才能取得。

取得工作租约的过程检查两次 `closing`：

1. 请求进入时先看 Session 是否已经开始关闭。
2. 取得读租约后再看一次。因为第一步检查之后、真正持锁之前，可能刚好有另一个线程把 `closing` 打开。

第二次检查失败时，请求立即释放租约并拒绝执行。只有第二次检查仍通过，工作才开始。`WorkLease` 随工作结束自动释放，因此 Loop、工具收尾和完成回调都结束后，冷却或销毁才能取得写租约并继续。

```mermaid
sequenceDiagram
    participant W as 工作请求
    participant S as Session
    participant C as 冷却或销毁

    W->>S: 请求开始工作
    S->>S: 检查 closing
    S->>S: 取得工作读租约
    S->>S: 再检查 closing
    alt 已经开始关闭
        S-->>W: 释放租约并拒绝
    else 仍然开放
        S-->>W: 开始工作
    end

    C->>S: 设置 closing=true
    C->>S: 等待生命周期写租约
    Note over C,S: 写租约必须等全部读租约释放
    W->>S: 工作结束，释放读租约
    S-->>C: 取得写租约，提交冷却或销毁
    S-->>W: 后续新请求直接拒绝
```

冷却和销毁对租约的处理不同。冷却调用 `try_close`，如果此刻仍有工作持有读租约，它立即放弃这次冷却并重新开放 Session；用户下次再触发冷却即可。销毁不能一直等所有工作自然结束，因此先设置 `closing`，再取消主/子 Agent 的 Run 和后台工作，随后等待写租约。写租约返回时，已经没有工作能继续使用这个 Session。

`active_work` 用于记录仍持有工作租约的调用数量。它覆盖了一个很短但重要的窗口：请求已经进入 Session，工作还没有在 Runtime 状态上体现为 `Running`。Manager 和 daemon 可以用它判断会话是否仍有实际工作，但不能用 `active_work == 0` 代替写租约来完成关闭；真正的互斥由生命周期锁保证。

### 5.3 冷却

`SessionManager::unload_session` 只移除内存中的 Session。冷却前必须满足：

- 没有运行中的 Run。
- 没有排队输入。
- 没有等待审批或回答的问题。
- 没有运行中的后台任务。

冷却成功后，消息、配置、输入账本、任务登记、附件和快照都保留。再次打开时重新建立 Runtime 和读模型。

如果冷却过程中发现还有工作，Session 会撤销关闭状态并继续留在内存中，已经收尾的任务仍能找到自己的会话。

### 5.4 销毁

销毁 Session 时，系统先取消会话级令牌，再取消主 Agent 和全部子 Agent 的当前 Run，关闭本会话的后台任务管理器，并等待所有工作退出。

工作停止后，数据库事务删除会话索引、Agent 配置、消息历史、历史操作、排队输入和后台任务。随后移除内存 Session，并删除该会话的数据目录。

顺序不能反过来。先删除数据库或数据目录，后台 Loop、子 Agent 回调或工具收尾仍可能尝试写入已经消失的事实；先取消并等待工作退出，才能保证后续删除看到的是一个不再增长的状态。数据库事务先于内存移除和数据目录删除，是为了让“持久事实已删除”成为提交点；中途失败时，Session 仍保持 Closing，避免把半删除状态重新当成活跃会话使用。

```mermaid
flowchart LR
    none["不存在"] --> active["活跃<br/>在内存中"]
    active --> cooling["冷却中"]
    cooling -->|"仍有工作"| active
    cooling -->|"工作已结束"| cold["不在内存"]
    cold -->|"重新打开"| active
    active --> closing["Closing"]
    cold --> closing
    cooling --> closing
    closing -->|"事实删除完成"| destroyed["已销毁"]
    closing -->|"删除失败，等待重试"| closing
```

销毁失败发生在数据库删除阶段时，Session 保持 Closing，已经取消的执行不会恢复。下一次销毁调用可以继续尝试删除持久事实。

### 5.5 子 Agent 生命周期

```mermaid
flowchart LR
    created["创建"]
    active["Active<br/>执行中"]
    idle["Idle<br/>保留 Runtime"]
    hibernated["Hibernated<br/>身份和历史保留"]
    removed["从成员表移除"]

    created --> active
    active -->|"Run 结束"| idle
    idle -->|"收到新任务"| active
    idle -->|"空闲超时"| hibernated
    hibernated -->|"唤醒并派活"| active
    idle -->|"释放"| removed
    hibernated -->|"释放"| removed
```

主 Agent 与 Session 同生命周期。子 Agent 的 `AgentEntry` 可以比 Runtime 活得更久：休眠时释放 Runtime，唤醒时根据 `agents` 中的配置和该 agent 的消息历史重建。成员的事件流也跟随 `AgentEntry`，不会因 Runtime 休眠而换掉身份。

子 Agent 池有会话级容量上限（`agent.max_sub_agents`，默认 10），运行中、待机和休眠的成员都会占用名额，必须释放一个才能再创建新的成员。创建和命名检查在同一把池锁内完成，展示名在会话内唯一，真正寻址仍以 agent id 为准；这样模型可以用短名字派发任务，又不会因为重名把指令发给错误成员。

## 6. 环境、设置和资料放在哪

| 内容                                                             | 作用域               | 保存与生效方式                                                         |
| ---------------------------------------------------------------- | -------------------- | ---------------------------------------------------------------------- |
| `workspace`                                                    | Session              | 随 `sessions` 索引保存，决定会话归属哪个项目                         |
| `working_dir`                                                  | AgentConfig          | 随 Agent 配置保存，决定实际执行目录                                    |
| 模型、温度、思考档位、工具范围、上下文策略、fallback、token 预算 | 单个 Agent           | 写入 `agents`；下一 Turn 读取当前配置                                |
| 权限规则                                                         | AgentRuntime         | 全局与项目规则在 Runtime 建立时加载，会话级规则随 Runtime 生命周期生效 |
| 当前文件、光标、选区等 IDE 信息                                  | 当前 Step            | 从 `UserContext` 采集，进入环境上下文                                |
| git 状态和系统环境                                               | 当前 Step            | 每步重新采集，变化作为运行时消息注入                                   |
| 项目说明书                                                       | 工作区               | 从用户级、项目根和子目录的 `AGENTS.md` 等文件加载                    |
| 用户附件                                                         | Session              | 复制到 `sessions/<session_id>/uploads/`，消息中引用副本              |
| 编辑快照和大工具结果                                             | Session              | 保存在 Session 数据目录，供 rewind 和后续读取                          |
| 后台任务输出                                                     | Session 与发起 Agent | 登记中包含 `origin_agent`，输出按任务 id 读取                        |
| 知识库                                                           | 全局共享             | 通过知识库 App 查询，不随 Session 销毁                                 |

环境信息只影响当前 Step 的模型输入。AgentConfig 决定后续 Turn 如何调用模型。消息、排队输入和任务登记是需要跨进程恢复的事实。

这张作用域表的方向是：越接近某一次执行的内容，生命周期越短；越接近对话身份的内容，生命周期越长。IDE 光标和 git 状态只对当前 Step 有意义，模型和工具范围属于某个 Agent 的长期能力，workspace 和会话索引属于整段对话。权限规则放在 Runtime，是因为审批沉淀出来的规则需要在本会话的后续调用中立即生效；知识库放在全局，是因为它本来就可以被多个 Session 查询。

会话内切换模型或思考档位时，Session 会同时更新主 Agent 的 Runtime 配置和 `agents` 当前配置。正在执行的 Turn 已经固定了自己的 Provider 和生成参数，所以变更从下一次 Turn 开始生效；这样不会让同一 Step 的上下文和请求协议在途中换轨。`update_user_context` 更新的是主 Agent 的上下文环境，子 Agent 拥有自己的 ContextManager，不会因为主 Agent 的编辑器焦点变化而自动共享这份临时环境。

## 7. 代码落点

| 概念       | 代码符号                                 | 职责                                                                                | 源文件                                                                                                            |
| ---------- | ---------------------------------------- | ----------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------- |
| 会话管理   | `SessionManager`                       | 创建、装载、列出、冷却和销毁 Session                                                | `wem-rs/crates/wem-core/src/agent/sessions/manager.rs`                                                          |
| 会话       | `Session`                              | 保存会话身份、成员表、关闭门和执行资源                                              | `wem-rs/crates/wem-core/src/agent/sessions/session/state.rs`                                                          |
| 成员       | `AgentEntry`、`AgentMembershipState` | 保存主/子 Agent 的身份、事件流、Runtime 和 Run 句柄；协议状态按 Runtime 投影        | `wem-rs/crates/wem-core/src/agent/sessions/session/state.rs`、`wem-rs/crates/wem-protocol/src/event.rs`             |
| 执行现场   | `AgentRuntime`、`AgentRunState`      | 保存配置、上下文、输入队列、取消令牌和当前 Run 状态                                 | `wem-rs/crates/wem-core/src/agent/runtime/agent.rs`、`wem-rs/crates/wem-protocol/src/event.rs`                |
| 消息历史   | `AgentMessageLog`、`Message`         | 追加消息并按压缩、清空、回退边界派生有效历史                                        | `wem-rs/crates/wem-core/src/agent/sessions/agent_message_log.rs`、`wem-rs/crates/wem-protocol/src/message.rs` |
| 历史分页   | `AgentHistoryPage`                     | 按 opaque cursor 提供消息和压缩、清空、回退、Run 收尾边界                           | `wem-rs/crates/wem-protocol/src/session.rs`                                                                     |
| 会话依赖   | `SessionDeps`                          | 注入数据库、模型、App、Hooks、统计和上下文策略                                      | `wem-rs/crates/wem-core/src/agent/sessions/session_deps.rs`                                                     |
| 执行资源   | `ExecutionResources`                   | 保存任务登记、后台命令和文件读取状态                                                | `wem-rs/crates/wem-core/src/agent/runtime/resources.rs`                                                         |
| 长任务     | `TaskRegistry`、`TaskSource`         | 提供后台命令和子 Agent 的查询、输出和停止入口；子 Agent 状态按需投影                | `wem-rs/crates/wem-core/src/agent/tasks/registry.rs`                                                            |
| 取消与关闭 | `RunHandle`、`WorkLease`             | 等待 Run 退出，协调工作与冷却、销毁                                                 | `wem-rs/crates/wem-core/src/agent/runtime/agent.rs`                                                             |
| 会话快照   | `SessionSnapshot`                      | 提供成员表、排队输入和主 Agent 快照；主 Agent 配置只在 `main_agent.config` 中提供 | `wem-rs/crates/wem-protocol/src/session.rs`                                                                     |
| Agent 快照 | `AgentSnapshot`、`AgentStreamEvent`  | 恢复单个 Agent 的状态，并继续接收该 Agent 的实时事件                                | `wem-rs/crates/wem-protocol/src/session.rs`                                                                     |
