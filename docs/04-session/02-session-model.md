# Session：一个工作目录下的一段对话

会话（Session）是某一目录下指定的对话空间。它用会话 id 标识自己，记录自己属于哪个 workspace，并组织这段对话里的主 Agent、子 Agent、消息历史和长任务。

例如，用户在 `C:\repo\demo` 新建一个会话，要求 Agent 修改代码、运行测试。主 Agent 可以派一个子 Agent 检查另一部分代码，也可以把耗时命令转入后台。用户关掉客户端，第二天重新打开同一会话时，对话、子 Agent 身份和工具编辑快照仍然存在，可以继续工作或撤销文件修改；已经中断的 Run 不会在后台自动重跑。

同一工作目录可以有多段 Session。它们分开保存对话、配置、排队输入和任务登记，但使用真实的同一份工作区文件。一个 Session 修改了 `src/main.rs`，其他 Session 下次读取时看到的也是修改后的文件。

从结构上看，一个 Session 包含四类内容：

1. 会话身份：`id`、`workspace` 和主 Agent 的持久历史键。
2. Agent 成员：一个主 Agent，以及若干可休眠、可释放的子 Agent。
3. 执行资源：本会话内各 Agent 使用的工具实例、后台命令、持久进程和文件追踪。
4. 持久事实：消息历史、Agent 配置、排队输入、任务登记以及附件和快照文件。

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
    event_tx: AgentEventStream,
}
```

`id` 是会话的唯一身份。`workspace` 表示会话属于哪个项目；全局助手的 workspace 为空。主 Agent 的消息历史键由 `id` 推导为 `main-{session_id}`；子 Agent 直接使用自己的 agent id 作为历史键。

`main_agent` 和 `sub_agents` 共同组成会话成员表。主 Agent 固定存在，子 Agent 按需创建。成员组织由 Session 管理：查找成员、扫描空闲成员、取消子 Agent、会话销毁时统一取消，都从这里开始。

`execution` 是本会话独占的运行资源，包括任务登记、持久进程、后台命令和文件追踪。`deps` 是装配 Session 时注入的共享服务，包括数据库、模型注册表、App 目录、Hooks 和统计。

## 2. Session、Agent 和 Runtime 如何分工

### 2.1 Session 是对话边界

Session 的生命周期比一次 Run 长，也比一个 AgentRuntime 长。客户端暂时没有打开某段历史对话时，Session 可以从内存中冷却；再次打开时，`SessionManager` 会从持久事实重新装配它。

Session 同时是并发关闭的边界。新的 Run、成员操作和维护工作需要先取得工作读租约；冷却和销毁会关闭入口并取得生命周期写租约。取得写租约后，不会再有新工作从关闭检查的缝隙里进入。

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
    pub started_at: String,
    pub last_active: Instant,
    pub run: Option<RunHandle>,
    pub transition: Option<AgentTransition>,
}
```

`runtime` 为 `Some` 时，成员有一个活着的执行现场。子 Agent 长时间空闲后可以休眠，此时 `runtime` 变成 `None`，但成员身份、名字、摘要和历史仍然存在。再次派活时，从该子 Agent 的消息历史重建 Runtime。

`run` 指向当前 Run 的等待句柄。取消和释放成员时，操作会等待这个 Run 真正退出，再提交新的成员状态。`transition` 标记正在执行的关闭动作；这个窗口内不再接收新任务。

客户端看到的三态是 `AgentMembershipState`：

| 状态 | 含义 |
| --- | --- |
| `Active` | 成员正在执行，或有待执行的 Run |
| `Idle` | 成员保留 Runtime，当前没有 Run |
| `Hibernated` | 成员保留身份和消息历史，Runtime 已释放 |

成员是否处于 `Active` 或 `Idle` 由 Runtime 状态派生；`Hibernated` 由成员没有 Runtime 派生。释放成员会直接移出成员表，历史保留为归档。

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

### 2.4 Run、Loop 和 Step

这三个词描述同一次工作的不同层级：

- **Run**：AgentRuntime 接受工作后启动的一次完整执行，从开始一直到完成、失败或取消。
- **Loop**：Run 内反复执行的“组装上下文、请求模型、执行工具”循环。
- **Step**：一次模型调用，以及该次响应要求的全部工具调用。

`AgentRunState` 描述 Run 的执行状态：`Idle`、`Running`、`WaitingForUser`、`Settled`、`Cancelled`、`Error`。`AgentMembershipState` 是客户端读取成员生命周期时的投影，内部不保存第二份状态。

这一层拆分的直接原因是成员会被休眠和唤醒。子 Agent 的身份需要跨 Runtime 存活，后台任务需要跟随 Session 一起关闭，主 Agent 又必须始终作为默认输入入口。将身份、运行现场和会话资源分别放在 `AgentEntry`、`AgentRuntime` 与 `ExecutionResources`，可以让这些生命周期各自变化，同时在 Session 关闭时统一收束。

## 3. Session 怎样运转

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

### 3.2 Agent 决定立即执行还是排队

消息先进入目标 AgentRuntime。Runtime 处于 `Idle` 时，消息进入新一轮 Run；Runtime 正在执行或等待用户处理审批、提问时，消息写入 `pending`，同时由输入账本记录为待消费输入。

排队消息有两种投递时机：

- `Steer`：在下一个 Step 边界进入上下文，适合追加约束或纠正方向。
- `FollowUp`：等当前 Loop 不再调用工具后继续执行，适合追加任务。

一轮 Loop 结束时，如果 FollowUp 队列非空，当前 Run 会继续处理这些消息；只有队列清空后才发送 `RunSettled`。

### 3.3 Step 组装完整上下文

模型并不能直接读取 AgentMessageLog。每一步都会生成一份 `ModelContext`，按顺序包含：

1. System Prompt。
2. 当前可用工具声明。
3. 环境信息和临时运行时消息。
4. 从消息历史投影出的有效消息列表。

消息历史保存用户、助手、思考、工具调用和工具结果。`MessageView` 根据压缩、清空和回退边界，从原始消息派生出当前有效消息。`ModelContext` 再把环境、工具定义等本次调用专用的内容放到对应位置。

### 3.4 工具和子 Agent

工具调用在当前 Step 内执行。普通工具的参数和结果作为 `ToolUse`、`ToolResult` 内容块写回消息历史。耗时命令可以转入后台，并通过 TaskRegistry 提供状态、输出和停止入口；后台命令另写 `background_tasks`，重启后能恢复登记，旧 daemon 留下的运行中进程会标记为中断。子 Agent 的 TaskRecord 由成员表现场投影，不另存一份状态。任务完成后的通知回到当前 Session 的主 Agent，完整输出仍通过任务 id 读取。

主 Agent 可以创建子 Agent。创建时 Session 增加一个 `AgentEntry`，子 Agent 获得自己的 agent id、Runtime 和 AgentMessageLog。子 Agent 的执行过程留在自己的消息流中，完成后向主 Agent 发送汇报。

### 3.5 实时事件和对话事实分开

执行过程中有两类输出：

- 用户消息、助手消息，以及包含 `ToolUse`、`ToolResult` 内容块的消息，是对话事实，写入 `AgentMessageLog`。
- `AgentEvent` 是实时过程，包括文字增量、思考增量、工具进度和阶段变化，通过该 Agent 的事件流推送给客户端。

客户端首次进入会话时，`session.subscribe` 一次取得 `SessionSnapshot`，并建立 Session 元数据和主 Agent 事件订阅；客户端切换或恢复子 Agent 时再订阅该 Agent，并取得 `AgentSnapshot`。之后接收 `SessionMetadataNotification` 和 `AgentStreamEvent`。每段事实只存一份，实时事件只用于显示正在发生的过程。

## 4. 保存什么，恢复什么

Session 的持久状态分布在 SQLite 表、会话数据目录和工作区文件中：

| 数据 | 保存位置 | 用途 |
| --- | --- | --- |
| 会话索引 | `sessions` | 会话列表、标题、workspace、更新时间 |
| Agent 身份与配置 | `agents` | 主/子 Agent 的名字、摘要、状态和 `AgentConfig` |
| 消息历史 | `agent_messages` | 用户、助手、思考、工具调用和工具结果 |
| 历史操作 | `agent_history_ops` | 清空、压缩、回退和 Run 收尾等边界 |
| 待处理输入 | `agent_inputs` | 忙时和崩溃恢复期间尚未进入对话的消息 |
| 后台命令 | `background_tasks` | 后台命令状态、发起 Agent 和结果摘要 |
| 附件与快照 | `sessions/<session_id>/` | 用户上传图片、文件快照和大工具结果 |
| 工作区文件 | `working_dir` | 实际源码和用户文件 |

主 Agent 的消息历史键是 `main-{session_id}`，子 Agent 使用自己的 agent id。这样主对话和每个子 Agent 都能独立分页、压缩、回退和恢复。

Session 装载时按下面的顺序重建：

1. 读取 `sessions` 索引和主 Agent 配置。
2. 处理未完成的 rewind 文件恢复意向。
3. 从 `agent_messages` 和 `agent_history_ops` 计算当前有效消息。
4. 把 `agent_inputs` 中尚未消费的主 Agent 输入转成正式用户消息。
5. 读取后台任务和子 Agent 登记。
6. 创建 Session、主 AgentRuntime，并把子 Agent 以休眠成员放回成员表。
7. 恢复后台任务登记，把旧 daemon 留下的运行中命令标成中断。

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

## 5. 建立、冷却和销毁

### 5.1 建立

`SessionManager::create_session` 分配会话 id，写入主 Agent 配置，建立会话级取消令牌、事件通道、`ExecutionResources` 和主 AgentRuntime。主 Agent 从这一刻起属于 Session。

新会话只有在第一条用户消息写入消息历史后才写入 `sessions` 列表行。空会话的 id 和主 Agent 配置会保留，但不会出现在正常的历史列表里。

### 5.2 活跃与关闭门

真实工作先取得工作读租约。新 Run 真正启动后，租约交给后台执行任务，直到 Loop 和完成回调都结束才释放。

冷却和销毁先设置 `closing`，阻止新工作进入，再等待生命周期写租约。写租约与全部工作读租约互斥。`active_work` 用于记录已经进入 Session、但 Runtime 还没有切换成 `Running` 的短暂工作窗口。

### 5.3 冷却

`SessionManager::unload_session` 只移除内存中的 Session。冷却前必须满足：

- 没有运行中的 Run。
- 没有排队输入。
- 没有等待审批或回答的问题。
- 没有运行中的后台任务。

冷却成功后，消息、配置、输入账本、任务登记、附件和快照都保留。再次打开时重新建立 Runtime 和读模型。

如果冷却过程中发现还有工作，Session 会撤销关闭状态并继续留在内存中，已经收尾的任务仍能找到自己的会话。

### 5.4 销毁

销毁 Session 时，系统先取消会话级令牌，再取消主 Agent 和全部子 Agent 的当前 Run，终止本会话的持久进程，并等待所有工作退出。

工作停止后，数据库事务删除会话索引、Agent 配置、消息历史、历史操作、排队输入和后台任务。随后移除内存 Session，并删除该会话的数据目录。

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

## 6. 环境、设置和资料放在哪

| 内容 | 作用域 | 保存与生效方式 |
| --- | --- | --- |
| `workspace` | Session | 随 `sessions` 索引保存，决定会话归属哪个项目 |
| `working_dir` | AgentConfig | 随 Agent 配置保存，决定实际执行目录 |
| 模型、温度、思考档位、工具范围、上下文策略、fallback、token 预算 | 单个 Agent | 写入 `agents`；下一 Turn 读取当前配置 |
| 权限规则 | AgentRuntime | 全局与项目规则在 Runtime 建立时加载，会话级规则随 Runtime 生命周期生效 |
| 当前文件、光标、选区等 IDE 信息 | 当前 Step | 从 `UserContext` 采集，进入环境上下文 |
| git 状态和系统环境 | 当前 Step | 每步重新采集，变化作为运行时消息注入 |
| 项目说明书 | 工作区 | 从用户级、项目根和子目录的 `AGENTS.md` 等文件加载 |
| 用户附件 | Session | 复制到 `sessions/<session_id>/uploads/`，消息中引用副本 |
| 编辑快照和大工具结果 | Session | 保存在 Session 数据目录，供 rewind 和后续读取 |
| 后台任务输出 | Session 与发起 Agent | 登记中包含 `origin_agent`，输出按任务 id 读取 |
| 知识库 | 全局共享 | 通过知识库 App 查询，不随 Session 销毁 |

环境信息只影响当前 Step 的模型输入。AgentConfig 决定后续 Turn 如何调用模型。消息、排队输入和任务登记是需要跨进程恢复的事实。

## 7. 代码落点

| 概念 | 代码符号 | 职责 | 源文件 |
| --- | --- | --- | --- |
| 会话管理 | `SessionManager` | 创建、装载、列出、冷却和销毁 Session | `wem-rs/crates/wem-core/src/agent/sessions/manager.rs` |
| 会话 | `Session` | 保存会话身份、成员表、关闭门和执行资源 | `wem-rs/crates/wem-core/src/agent/sessions/session.rs` |
| 成员 | `AgentEntry`、`AgentMembershipState` | 保存主/子 Agent 的身份、事件流、Runtime 和 Run 句柄；协议状态按 Runtime 投影 | `wem-rs/crates/wem-core/src/agent/sessions/session.rs`、`wem-rs/crates/wem-protocol/src/event.rs` |
| 执行现场 | `AgentRuntime`、`AgentRunState` | 保存配置、上下文、输入队列、取消令牌和当前 Run 状态 | `wem-rs/crates/wem-core/src/agent/runtime/agent.rs`、`wem-rs/crates/wem-protocol/src/event.rs` |
| 消息历史 | `AgentMessageLog`、`Message` | 追加消息并按压缩、清空、回退边界派生有效历史 | `wem-rs/crates/wem-core/src/agent/sessions/agent_message_log.rs`、`wem-rs/crates/wem-protocol/src/message.rs` |
| 历史分页 | `AgentHistoryPage` | 按 opaque cursor 提供消息和压缩、清空、回退、Run 收尾边界 | `wem-rs/crates/wem-protocol/src/session.rs` |
| 会话依赖 | `SessionDeps` | 注入数据库、模型、App、Hooks、统计和上下文策略 | `wem-rs/crates/wem-core/src/agent/sessions/session_deps.rs` |
| 执行资源 | `ExecutionResources` | 保存任务、进程、后台命令和文件读取状态 | `wem-rs/crates/wem-core/src/agent/runtime/resources.rs` |
| 长任务 | `TaskRegistry`、`TaskSource` | 提供后台命令、持久进程和子 Agent 的查询、输出和停止入口；子 Agent 状态按需投影 | `wem-rs/crates/wem-core/src/agent/tasks/registry.rs` |
| 取消与关闭 | `RunHandle`、`WorkLease` | 等待 Run 退出，协调工作与冷却、销毁 | `wem-rs/crates/wem-core/src/agent/runtime/agent.rs` |
| 会话快照 | `SessionSnapshot` | 提供成员表、排队输入和主 Agent 快照；主 Agent 配置只在 `main_agent.config` 中提供 | `wem-rs/crates/wem-protocol/src/session.rs` |
| Agent 快照 | `AgentSnapshot`、`AgentStreamEvent` | 恢复单个 Agent 的状态，并继续接收该 Agent 的实时事件 | `wem-rs/crates/wem-protocol/src/session.rs` |
