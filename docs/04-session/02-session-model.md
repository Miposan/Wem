# Session：一段对话的完整模型

## 1. Session 是什么、有什么、架构是什么

会话（Session）是某个工作目录下的一段独立对话。你在项目里新建一个会话，之后发送的消息、启动的工具、派出的子 Agent 和产生的文件，都归到这段会话。关闭应用后再打开，仍然从这条记录继续。

同一目录可以有多段会话。它们共享项目目录，但每段会话的对话、模型配置、后台任务和附件互不影响。全局助手使用独立的工作目录，也是一段普通会话。

从使用者的角度看，一个 Session 主要回答三件事：

- 这段对话说过什么；
- 现在有哪些 Agent 在工作；
- 还有哪些后台任务没有结束。

落到代码，这三件事分别落在对话记录、Agent 成员和任务登记中。Session 把它们组织在同一个会话 id 下。

```mermaid
flowchart TB
    manager["SessionManager<br/>会话表与装载入口"]
    session["Session<br/>身份 · 成员 · 生命周期"]
    entry["AgentEntry<br/>主 Agent 或子 Agent 成员"]
    runtime["AgentRuntime<br/>配置 · 上下文 · 队列 · Run 状态"]
    history["AgentEventLog<br/>对话事实"]
    deps["SessionDeps<br/>daemon 注入的共享依赖"]
    execution["ExecutionResources<br/>任务 · 进程 · 后台 · 文件追踪"]
    tools["AppRegistry<br/>工具 App 目录"]
    tasks["TaskRegistry<br/>长任务观察与控制"]
    database["Database<br/>持久事实"]
    stream["AgentEventStream<br/>本 Agent 的实时过程"]

    manager --> session
    session --> entry
    entry --> runtime
    runtime --> stream
    entry --> history
    session --> deps
    session --> execution
    deps --> tools
    deps --> database
    execution --> tasks
```

`SessionManager` 是会话列表和装载入口。创建对话时，它分配 session id；打开历史对话时，它从持久事实恢复 Session；会话冷却和删除也由它统一协调。已经装进内存的 Session 之间彼此独立。

下面是 `Session` 的核心字段摘录：

```rust
pub struct Session {
    pub id: String,
    pub(crate) main_agent_id: String,
    pub workspace: Option<String>,
    pub(crate) main_agent: AgentEntry,
    pub(crate) sub_agents: Arc<DashMap<String, Arc<Mutex<AgentEntry>>>>,
    pub(crate) execution: Arc<ExecutionResources>,
    pub(crate) deps: SessionDeps,
}
```

`id` 区分具体对话，`workspace` 记录它属于哪个项目，`main_agent_id` 是主 Agent 对话日志的持久键。主 Agent 单独占一个字段，子 Agent 放在成员表中；`execution` 保存只属于这段对话的任务、进程、后台任务和文件追踪。

一个 Session 内有一个主 Agent，可以有多个子 Agent。每个成员用 `AgentEntry` 表示，成员表负责回答“谁属于这段对话”。主 Agent 始终有可执行的 AgentRuntime；子 Agent 休眠时只保留成员记录和自己的对话日志，再次派活时恢复运行时。

下面是 `AgentEntry` 的核心字段摘录，空闲时间和关闭动作标记由成员生命周期管理：

```rust
pub(crate) struct AgentEntry {
    pub runtime: Option<Arc<Mutex<AgentRuntime>>>,
    pub name: String,
    pub summary: String,
    pub status: AgentMembershipState,
    pub run: Option<RunHandle>,
}
```

`name` 和 `summary` 用于展示与寻址，`status` 表示成员在会话中的生命周期，`run` 让取消和释放操作等待当前 Run 真正退出。`runtime` 使用 `Option`，因为休眠的子 Agent 只需要保留成员身份和对话日志。

AgentRuntime 是成员当前的执行实体。它接住用户或主 Agent 交来的工作，维护配置、上下文、输入队列和当前运行状态。AgentEventLog 保存每个 Agent 的对话事实，所以主 Agent 的历史与每个子 Agent 的历史各自独立。

下面是 `AgentRuntime` 的执行现场字段：

```rust
pub struct AgentRuntime {
    pub config: AgentConfig,
    pub permission: Arc<Mutex<PermissionEngine>>,
    pub context_manager: Arc<Mutex<ContextManager>>,
    pub state: AgentRunState,
    pub pending: VecDeque<PendingMessage>,
    pub cancel: CancellationToken,
}
```

`config` 决定这个 Agent 怎样工作，`context_manager` 维护下一轮模型输入，`pending` 保存忙碌时到达的输入，`state` 和 `cancel` 分别表示当前 Run 的状态与停止信号。

Session 通过 `SessionDeps` 取得数据库、模型、工具目录、hooks 和统计；任务登记、进程管理、后台任务和文件追踪放在 Session 自己的 `ExecutionResources` 中。AgentRuntime 持有自己的 `AgentEventStream`；Session 只保留主 Agent 这份流的发送端，用于注入会话通知。工具执行时从 `ExecutionResources` 取运行服务，不从工具目录反向查找。

这些数据按会话 id 关联，分散保存在数据库和会话目录中。Session 卸载后，历史记录、配置和任务登记仍然存在；再次打开时，`SessionManager` 重新装配出内存对象。

因此，Session 在系统中承担三件事：标识一段对话，组织这段对话里的 Agent，并划定装载、冷却和销毁时的边界。

## 2. Session 怎样运转

一次对话从客户端提交输入开始。Session 只处理与整段对话有关的部分：确定输入属于哪个会话、避免重复提交、把附件变成会话内可长期引用的文件，再把消息交给目标成员。

### 2.1 输入进入 Session

客户端发送用户文本、附件路径和可选的 `request_id`。Session 先检查请求幂等性：已经处理过的 `request_id` 会被拒绝，正在处理的同一条请求按重试处理，不会再次启动执行。

图片附件会被复制到 `sessions/<session_id>/uploads/`，消息中保存复制后的路径。文本和有效附件组成一条用户 `Message`。普通用户消息默认交给主 Agent；派发、追加指令或终止子 Agent 的会话控制操作按 agent id 或唯一名称定位成员。

### 2.2 Session 把工作交给成员

主 Agent 是本段对话的默认执行者，也是用户输入的主要接收者。子 Agent 是额外成员，用来承担可以独立完成或需要隔离上下文的任务。每个子 Agent 拥有自己的 AgentRuntime 和 AgentEventLog，主对话只收到它的汇报与完成通知。

Session 管理成员集合、成员状态和按成员串行的操作。它让同一成员的派发、取消、休眠和释放依次发生，并确保会话关闭时能看见全部成员。AgentRuntime 决定一次具体任务怎样执行；Session 决定这些执行者是否属于当前对话，以及它们还能否接收新工作。

### 2.3 一轮执行期间发生什么

Agent 接受一条输入后，完整处理过程称为一个 Run。Run 内会反复执行 Loop，每轮 Loop 先组装上下文再请求模型；一次模型调用及其要求的工具批次称为一个 Step。

消息进入目标 AgentRuntime 后，先判断当前是否已有 Run。空闲时直接启动一轮；忙碌时，输入进入队列，并按 `DeliveryMode` 分成下一个 Step 生效和本轮结束后续跑两种时机。

```mermaid
flowchart LR
    client["客户端<br/>文本 · 附件 · request_id"]
    session["Session<br/>幂等 · 附件物化 · 路由"]
    runtime["目标 AgentRuntime<br/>空闲起 Run，忙时入队"]
    loop["Run / Loop / Step<br/>上下文 · 模型 · 工具"]
    history["AgentEventLog<br/>完整对话事实"]
    realtime["AgentEventStream<br/>文字增量 · 工具进度 · 阶段变化"]
    view["SessionSnapshot / SessionRoster<br/>当前读模型"]
    screen["客户端界面"]
    child["子 AgentRuntime"]
    child_history["子 AgentEventLog"]

    client --> session
    session --> runtime
    runtime --> loop
    loop --> history
    loop --> realtime
    history --> view
    view --> screen
    realtime --> screen
    loop -.->|"派发独立任务"| child
    child --> child_history
    child_history -.->|"汇报结果"| runtime
```

Loop 在每一步组装系统提示、当前 Agent 的有效历史、环境信息和工具声明，然后请求模型。模型要求调用工具时，运行时执行工具并把结果写回对话；模型不再要求工具且本轮续跑队列为空时，Run 落定，Agent 回到空闲。

执行过程中产生两类输出。对话消息、工具结果和影响有效历史的边界写入 AgentEventLog；文字增量、思考片段、工具进度和阶段变化作为 AgentEvent 推送给客户端。完整事实用于恢复，实时事件用于显示正在发生的过程。

### 2.4 超出当前一轮的工作

工具执行可能超过当前 Step 或 Run。耗时命令可以转入后台，持久进程可以继续运行，二者的状态、输出和停止入口登记到本 Session 的 TaskRegistry，后台命令同时写入 `background_tasks`。Session 装载时启动自己的通知消费者；任务完成后，通知直接交给本会话主 Agent，不经过 daemon 或其他 Session。

主 Agent 也可以把独立工作交给子 Agent。子 Agent 在 Session 中保留独立身份和 AgentEventLog，在 TaskRegistry 中提供统一的运行状态、输出和停止入口。子 Agent 完成后向主 Agent 汇报，主对话无需复制它的完整执行过程。

因此，后台命令、持久进程和子 Agent 都会超出一次 AgentRuntime 的同步调用，却仍受同一个 Session 边界约束。Session 冷却时不能留下仍在执行的成员任务；Session 销毁时会取消 Run、停止持久进程、等待后台任务退出并清理登记。

## 3. Session 的事实、恢复与客户端视图

事实是可以长期保存、用于恢复的行为记录和状态。投影是从事实与当前运行态计算出来、供模型或客户端读取的数据。恢复先装回事实，再建立运行时，最后按需生成投影。

| 客户端看到的内容   | 事实来源                                 |
| ------------------ | ---------------------------------------- |
| 对话消息           | `AgentEventLog`                        |
| 当前模型与思考设置 | `agents` 表中的 `AgentConfig`        |
| 排队输入           | `agent_inputs`                         |
| 后台命令与进程     | `background_tasks` 与 `TaskRegistry` |
| 附件、快照和大输出 | Session 数据目录                         |

`ContextWindow` 是当前 Agent 从对话日志和投影边界派生出的模型输入。`SessionSnapshot` 汇总会话配置、成员、排队输入、App generation 和主 Agent 快照；各 Agent 的完整对话快照由自己的 `AgentSnapshot` 提供。`SessionRoster` 只展开当前主 Agent、子 Agent 和仍在运行的后台任务；已经结束的任务记录仍可查询，但不会继续显示为活动任务。

装载一个不在内存中的 Session 时，`SessionManager` 按以下顺序恢复：

1. 检查 `sessions` 索引和主 Agent 的事实，无法从数据库恢复的会话拒绝装载。
2. 处理未完成的 rewind 恢复意向，确认日志与文件快照可以对上。
3. 从主 AgentEventLog 重放有效对话。
4. 把账本中尚未消费的输入转成正式用户消息并销账，不自动启动新一轮。
5. 读取主 Agent 配置、后台任务和子 Agent 登记。
6. 重新装配 Session 与主 AgentRuntime，把后台历史放回本 Session 的 TaskRegistry，把未释放的子 Agent 以休眠成员恢复。

装载完成后，客户端先 `session.subscribe` 取得 `SessionSnapshot`，再 `agent.subscribe` 取得主 Agent 快照。实时过程来自对应 Agent 的 `agent.event`，元数据变化来自 `session.metadata`；客户端无需重放整份对话日志来重建界面。

```mermaid
flowchart LR
    subgraph facts["事实"]
        history["AgentEventLog"]
        config["agents / AgentConfig"]
        inputs["agent_inputs"]
        tasks["background_tasks / TaskRegistry"]
        files["Session 数据目录"]
    end

    subgraph projections["投影与读模型"]
        context["ContextWindow"]
        view["SessionSnapshot"]
        roster["SessionRoster"]
        content["消息中的附件路径"]
        screen["客户端画面"]
    end

    runtime["AgentRuntime"]
    stream["AgentEventStream"]

    history --> context
    history --> view
    config --> view
    config --> roster
    inputs --> view
    tasks --> roster
    files --> content
    content --> view
    view --> screen
    roster --> screen
    runtime --> stream
    stream -->|"AgentEvent"| screen
```

## 4. Session 怎样建立、冷却和销毁

Session 有三个影响全生命周期的入口：创建、冷却和销毁。创建装出一段新对话的运行对象；冷却释放内存但保留事实；销毁终止全部工作并删除这段对话。

### 4.1 建立

`SessionManager::create_session` 分配会话 id 和主 Agent 的持久键，把主 Agent 的 `AgentConfig` 写入 `agents`，随后建立会话级取消令牌、主 Agent 的 AgentEventStream、主 AgentRuntime 和 Session 对象。主 Agent 在 Session 建立时立即成为成员。

空的 Session 只存在于内存和主 Agent 配置中。第一条用户消息写入 AgentEventLog 并物化 `sessions` 列表行，之后这段对话才会出现在历史会话列表。

### 4.2 活跃与关闭门

所有真实工作先取得工作读租约：新 Run、维护任务、成员派发和持久配置更新都通过这一入口。未继续执行的工作在离开入口时释放租约；真正启动 Run 后，租约移交给后台执行任务，直到 Loop 和完成回调都结束才释放。

冷却和销毁先设置 `closing`，阻止新工作进入，再等待生命周期写租约。写租约与全部工作读租约互斥，因此取得写租约时，Session 内不会再有已经越过关闭检查的执行。`active_work` 让管理器还能看见入口中已经计数、但 Runtime 尚未转为 Running 的工作。

### 4.3 冷却与重新打开

`SessionManager::unload_session` 在会话装载门内调用 `Session::try_close`。关闭检查确认主成员和其他成员都没有运行中的 Run、排队输入、等待审批、待回答问题和活动后台任务后，Session 才会取得写租约并移出内存。

冷却成功后，事件日志、Agent 配置、输入账本、后台登记和会话文件都保留。内存中的 TaskRegistry 记录和文件读取追踪会清空；再次打开时，从持久事实重新装配。

如果冷却过程中发现仍有工作，`try_close` 会撤销 `closing`，Session 留在内存继续服务。这样正在收尾的任务不会因为一次失败的冷却而失去归属。冷却成功后才停止通知消费者；活动任务存在时本就不会进入冷却。

### 4.4 销毁

销毁热 Session 时，先进入 Closing，取消会话级取消令牌，再取消主 Agent 和全部子 Agent 的当前 Run。会话级令牌是各轮令牌的父信号，因此关闭竞态中新启动的 Run 也会立即停止。

取消只发出退出信号。销毁流程随后终止属于该 Session 的持久进程，等待生命周期写租约，关闭后台任务跟踪器，并等待真实 Loop、完成回调和后台命令退出。全部工作停下后，数据库在一个事务中删除会话索引、主/子 Agent 配置、对话日志、排队输入和后台任务记录；随后清理 TaskRegistry 与文件追踪，移除内存 Session，最后删除会话数据目录。

销毁冷 Session 时没有 Runtime 和任务对象可等待，装载门直接删除同一组持久事实，再清理内存投影和会话数据目录。

### 4.5 失败与重试

冷却失败只影响本次冷却，Session 会重新开放入口。销毁失败发生在数据库删除阶段时，Session 保持 Closing，已取消的成员停止接收新工作，内存对象保留下来供下一次销毁调用重试。会话级取消已经发出，因此这个 Session 不会恢复为活跃状态。

```mermaid
flowchart LR
    none["不存在"] --> established["已建立"]
    established --> active["活跃<br/>在内存中"]
    active --> unloading["冷却中"]
    unloading -->|"仍有工作，撤销冷却"| active
    unloading -->|"工作已结束"| cold["不在内存"]
    cold -->|"重新打开"| active
    established --> closing["Closing"]
    active --> closing
    unloading --> closing
    cold --> closing
    closing -->|"事实和目录已删除"| destroyed["已销毁"]
    closing -->|"删除失败，等待重试"| closing
    destroyed --> none
```

## 5. 环境、设置和资料放在哪

`workspace` 决定 Session 出现在哪个项目下，主 Agent 的 `AgentConfig.working_dir` 决定实际执行目录。全局助手 Session 的 workspace 为空，执行目录落在用户工作区。

模型、温度、思考档位、工具白名单、上下文策略、fallback 和 token 预算属于单个 Agent 的 AgentConfig。主 Agent 和每个子 Agent 各自保存当前配置；从下一次 Turn 构造 Provider 请求时读取当前值。

CLI、插件或桌面端可以选择不同的 Agent，并把客户端不自行保存的状态留在 SessionManager 中。配置写入 `agents` 当前行后即可在重新装载时恢复，对话日志只保存对话事实。

| 内容                                                             | 作用域                               | 生命周期与恢复来源                                                                   |
| ---------------------------------------------------------------- | ------------------------------------ | ------------------------------------------------------------------------------------ |
| `workspace`、`working_dir`                                   | Session 与 AgentConfig               | workspace 随会话索引保存；working_dir 从主/子 Agent 配置恢复                         |
| 模型、温度、思考档位、工具范围、上下文策略、fallback、token 预算 | 单个 Agent                           | 保存到 `agents`；每次 Turn 读取当前配置                                            |
| 权限规则                                                         | AgentRuntime 的 `PermissionEngine` | 全局与项目规则在 Runtime 建立时加载；Session allow 随 Runtime 生命周期结束           |
| git、IDE、环境信息                                               | 当前 Step 的上下文                   | 每次组装环境时重新采集，不写入对话日志                                               |
| 项目说明书                                                       | 工作区                               | 从工作目录中的 `AGENTS.md` 或 `.wem/AGENTS.md` 加载，进入当前 Agent 的模型上下文 |
| 用户附件                                                         | Session                              | 保存在 `sessions/<session_id>/uploads/`，消息中引用复制后的路径                    |
| 知识库                                                           | 共享知识库                           | 存在于全局知识库，通过文档工具查询                                                   |
| 后台输出和大工具结果                                             | Agent 或 Session 数据目录            | 按会话和 agent id 定位，供 `task_output` 与后续读取使用                            |

环境信息影响当前 Step 的模型输入，配置影响后续 Turn 如何发起模型请求，持久事实影响 Session 重新打开后能恢复什么。三者作用域不同，恢复方式也不同。

## 6. 对象与代码落点

| 规范名             | 代码符号                                 | 职责                                                        | 源文件                                                                                                                    |
| ------------------ | ---------------------------------------- | ----------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------- |
| 会话               | `Session`                              | 保存身份、成员、关闭门、主事件流注入口和执行上下文                | `wem-rs/crates/wem-core/src/agent/sessions/session.rs`                                                                  |
| 会话管理           | `SessionManager`                       | 创建、装载、列出、冷却和销毁 Session                        | `wem-rs/crates/wem-core/src/agent/sessions/manager.rs`                                                                  |
| 成员行             | `AgentEntry`、`AgentMembershipState` | 标识主/子成员、保存生命周期与可选 Runtime                   | `wem-rs/crates/wem-core/src/agent/sessions/session.rs`、`wem-rs/crates/wem-protocol/src/event.rs`                     |
| 执行实体           | `AgentRuntime`                         | 保存单 Agent 的配置、上下文、队列、取消与 Run 状态          | `wem-rs/crates/wem-core/src/agent/runtime/agent.rs`                                                                     |
| 实时事件流         | `AgentEventStream`                    | 为单个 Agent 发送带 epoch 和序号的实时事件                  | `wem-rs/crates/wem-core/src/agent/runtime/stream.rs`                                                                   |
| Run 等待与工作租约 | `RunHandle`、`WorkLease`             | 等待一轮执行退出，并参与 Session 的冷卸载/销毁同步          | `wem-rs/crates/wem-core/src/agent/runtime/agent.rs`                                                                     |
| 会话依赖           | `SessionDeps`                          | 注入数据库、模型、工具目录、hooks 和统计               | `wem-rs/crates/wem-core/src/agent/sessions/session_deps.rs`                                                             |
| Session 执行资源   | `ExecutionResources`                   | 持有本会话的任务登记、进程管理、后台任务和文件追踪          | `wem-rs/crates/wem-core/src/agent/runtime/resources.rs`                                                                 |
| 对话事实           | `AgentEventLog`、`HistoryEvent`      | 追加和重放对话消息及有效历史边界                            | `wem-rs/crates/wem-core/src/agent/sessions/agent_event_log.rs`、`wem-rs/crates/wem-core/src/agent/sessions/events.rs` |
| 长任务登记         | `TaskRegistry`                         | 提供后台命令、持久进程和子 Agent 的统一观察、输出与终止入口 | `wem-rs/crates/wem-core/src/agent/tasks/registry.rs`                                                                    |
| 会话读模型         | `SessionSnapshot`、`SessionRoster`   | 向客户端提供对话、配置、成员、队列和活动任务投影            | `wem-rs/crates/wem-protocol/src/session.rs`                                                                             |
