# Agent 内核：一次 Run 怎样完成

用户在会话里输入“修好失败的测试”。Session 先完成消息入口处理：确认会话没有关闭，复制附件并构造完整消息，处理 `request_id` 幂等；普通用户消息交给主 Agent，系统通知按发起 Agent 分流。主 Agent 当前空闲时接受这条消息，启动一次 Run；忙碌时先把消息记入队列。

Run 开始后，主 Agent 的 `AgentRuntime` 创建 `AgentLoop`。循环先组装模型输入，再等待模型流式返回。模型要求读文件和运行测试时，循环执行工具、写入结果，然后回到下一次模型调用；模型给出最终回答且没有后续消息时，Run 落定，Session 回到空闲。

## 1. AgentRuntime 在系统里的位置

Session 保存一段对话的范围、成员和会话级资源。每个成员由 `AgentEntry` 表示；主 Agent 和处于可执行状态的子 Agent 各自持有 `AgentRuntime`。`AgentRuntime` 执行单个 Agent 的工作，每次 Run 再创建一个 `AgentLoop`。

```mermaid
flowchart TB
    manager["SessionManager<br/>会话集合与装配"]
    session["Session<br/>对话范围与成员"]
    main["AgentEntry<br/>主 Agent 身份"]
    sub["AgentEntry<br/>子 Agent 身份"]
    main_rt["AgentRuntime<br/>主 Agent 执行现场"]
    sub_rt["AgentRuntime<br/>子 Agent 执行现场"]
    loop_["AgentLoop<br/>一次 Run 的执行体"]
    context["ContextManager<br/>上下文组装、压缩与计量"]
    permission["PermissionEngine<br/>工具权限判定"]
    execution["ExecutionResources<br/>任务、进程、后台执行、AppHost、文件追踪"]
    deps["SessionDeps<br/>模型、App、Hooks、数据库、统计"]

    manager --> session
    session --> main
    session --> sub
    main --> main_rt
    sub -.->|"休眠时释放"| sub_rt
    main_rt --> context
    main_rt --> permission
    main_rt --> loop_
    sub_rt --> context
    sub_rt --> permission
    sub_rt --> loop_
    session --> execution
    session --> deps
```

`AgentRuntime` 保存一个 Agent 跨 Run 仍然存在的执行状态：

```rust
pub struct AgentRuntime {
    pub id: String,
    pub kind: AgentKind,
    pub parent: Option<String>,
    pub config: AgentConfig,
    pub permission: Arc<Mutex<PermissionEngine>>,
    pub(crate) context_manager: Arc<Mutex<ContextManager>>,
    pub state: AgentRunState,
    pub pending_interaction: Option<PendingInteraction>,
    pub pending: VecDeque<PendingMessage>,
    pub cancel: CancellationToken,
    pub session_cancel: CancellationToken,
    pub run_generation: u64,
    deps: RuntimeDeps,
}
```

身份字段决定这个 Runtime 是谁。`id` 在会话内唯一，主 Agent 固定使用 `main`；`kind` 区分主 Agent 和子 Agent；子 Agent 的 `parent` 指向派发者。`config` 保存模型、工作目录、工具范围、上下文策略和单次 Run 预算。

`permission` 和 `context_manager` 是每个 Agent 独立的执行服务。ContextManager 跨 Run 保留有效消息视图、压缩状态和 token 计量，新 AgentLoop 直接复用。`state` 描述当前 Run；`pending_interaction` 只放一个审批或提问，因为客户端同一时刻只处理一个用户交互；`pending` 保存忙碌期间到达的消息。`cancel` 只取消当前 Run，`session_cancel` 在整段 Session 销毁时取消所有后代工作。`run_generation` 防止上一轮迟到的收尾覆盖新一轮状态。

`deps` 是 `RuntimeDeps` 快照，包含模型注册表、App 目录、Hooks、统计、事件流、消息持久化回调，以及本 Session 的 `ExecutionResources`。Runtime 通过这些依赖创建 AgentLoop。Loop 只需要 `session_id` 和 `agent_id` 寻址，不需要反向持有 Session。

`persist_fn` 把消息事实写入 `AgentMessageLog`，`event_tx` 只发送当前过程的增量事件。客户端从事件流看到正在生成的文本，下一次 Step 从 ContextManager 读取已经持久化的消息。两条路径分开后，逐字输出不会写成一串历史记录，恢复时也有完整事实可读。

这些共享服务由 `SessionDeps` 装配：`ModelRegistry` 把模型名解析成 Provider 配置，`AppRegistry` 保存可安装的 App operation，`HookEngine` 在输入、工具和停止边界执行生命周期钩子，`AgentStats` 累计步骤、token 和工具调用统计。`ContextManager` 在每个 Step 从这些服务中取当前快照。

主 Agent 和子 Agent 使用同一个 `AgentRuntime` 类型。主 Agent 跟随 Session 建立和销毁；子 Agent 的身份保存在 `AgentEntry` 中，Runtime 可以在空闲后释放，下一次派遣时从配置和消息历史重建。权限、工具范围和是否允许继续派发，由 Agent 角色、配置和 `AgentToolSet` 共同约束。

### 1.1 Run、Turn、Loop 和 Step

这四个词对应不同的边界：

| 名称 | 起点和终点 | 对应对象 |
| --- | --- | --- |
| Run | Runtime 空闲时由 `deliver` 启动 Loop，到 `RunSettled` 为止 | `AgentRuntime` 的当前执行状态 |
| Turn | 一组输入从模型开始处理，到该组不再要求工具；一个 Run 可以包含多个 Turn | `TurnModel` |
| Loop | 一次 Run 内的循环执行实例 | `AgentLoop` |
| Step | 一次模型调用及其要求的全部工具执行 | `StepInput`、`ModelOutput` |

Run 是一次完整执行。忙碌期间排队的消息可以并入当前 Run，所以一个 Run 可能处理多组用户输入。

Turn 是模型配置的冻结边界。Turn 开始时生成 `TurnModel`，把模型、Provider、上下文额度和 AgentConfig 固定下来；这个 Turn 的所有 Step 共用同一份配置。后续输入在同一 Run 中形成新 Turn 时，会重新解析配置，因此切换模型或思考档位可以从下一个 Turn 生效，不会把同一个 Step 的上下文与请求协议中途换轨。

Loop 是实现 Run 的循环对象，每次 Run 创建一个。它持有本 Run 的取消令牌、事件发送端和本 Step 的上下文快照。

Step 是模型一次决策。一次 Step 从准备上下文开始，到该次响应要求的工具全部执行并写入历史为止。模型没有要求工具时，这个 Step 同时接近本轮 Turn 的终点。

## 2. 一条输入怎样进入 Run

Session 的入口检查只处理消息能否进入这段对话：先取得工作租约，确认会话没有在关闭或销毁；再把文本和附件构造成完整 `Message`，附件复制到会话数据目录，文本和有效附件都为空时直接忽略；最后规范化并检查 `request_id`，避免同一次客户端重试启动两轮执行。入口检查完成后，消息统一进入 `AgentRuntime::deliver`。判忙闲、排队和启动 Run 都在这里完成。

```mermaid
sequenceDiagram
    participant C as 客户端
    participant S as Session
    participant R as AgentRuntime
    participant L as AgentLoop
    participant P as Provider
    participant T as Tool

    C->>S: 用户消息与 request_id
    S->>S: 取工作租约 / 物化附件 / request_id 幂等
    S->>S: 普通用户消息路由给主 Agent
    S->>R: deliver(message, timing)
    alt Agent 空闲
        R->>R: state = Running<br/>run_generation += 1
        R->>L: 创建本次 Run 的 AgentLoop
    else Agent 正在运行或等待用户
        R-->>C: InputQueued(排队位置)
    end

    loop Run 内的每个 Step
        L->>L: prepare_step
        L->>P: 请求流式生成
        P-->>L: 文本、思考、工具调用
        opt 模型要求工具
            L->>T: 执行工具批次
            T-->>L: ToolResult
        end
    end

    L-->>C: RunSettled
```

### 2.1 忙碌时排队

`AgentRuntime` 只把 `Running` 和 `WaitingForUser` 视为忙碌。此时新消息写入 `pending`，同时通过输入持久化回调写入输入账本，并广播 `InputQueued`。

队列条目带两种投递时机：

- `NextStep`：在下一个 Step 组装之前进入历史，适合用户在模型继续调用工具前追加约束。
- `NextTurn`：等模型本轮不再要求工具时进入历史，适合追加下一件任务。

Run 开始时先排空队列中更早积压的 `NextStep`，再写入触发本次 Run 的消息。循环每进入一个 Step 前再次领取 `NextStep`。模型给出不带工具调用的回答后，运行领取 `NextTurn`；队列非空时继续同一个 Run，并重新生成 `TurnModel`。

`request_id` 用于用户消息幂等。请求真正启动新 Run 时记入 `active_request_id`，收尾后移入近期去重窗口；重发已处理的 id 不会再启动一轮。

### 2.2 空闲时启动

Session 先检查 `request_id` 是否正在处理或已经处理过，再把用户消息交给 `deliver`。Runtime 空闲且允许唤醒时，`deliver` 在同一把锁内完成以下动作：

1. 把更早的排队输入提前到 `NextStep`，保持原有先后顺序。
2. 将状态改为 `Running`，执行代数加一。
3. 记录本次请求的幂等键。
4. 从 `session_cancel` 派生一个新的轮级取消令牌。
5. 用当前 Runtime、Session 执行资源和持久化回调创建 `AgentLoop`。

执行任务接管 Session 的工作租约，直到 Loop 和完成回调都退出。冷却或销毁会话必须等待这项租约释放。

### 2.3 触发输入由队列投递

用户输入只有一个入口：`deliver` 把它写进待投递队列（`InputQueued`）。Loop 起步时排空队列里更早积压的条目，逐条写日志并销账（`InputClaimed`），同时写入该 Agent 的消息历史，状态置为 `Running`，然后解析第一个 `TurnModel`。子 Agent 的任务指令随出生上下文（`initial_context`）直接落历史；唤醒类事件（子 Agent 落定通知、后台命令完成）只负责让队列里的条目有 Loop 可投递。

`AgentLoop::run` 因此不接收「首条消息」参数。同一份输入有第二个入口时，排序、落账与 Hook 的处理迟早有一处落后于另一处。

## 3. 一个 Step 怎样执行

一次 Step 的骨架如下：

```mermaid
flowchart TB
    boundary["Step 边界<br/>领取 NextStep 输入"]
    prepare["prepare_step<br/>冻结 TurnModel 与 ModelContext"]
    generate["generate_model_output<br/>流式解析 ModelOutput"]
    tools{"模型要求工具？"}
    execute["execute_tools<br/>权限、并发、结果整形"]
    persist_tool["写入 ToolResult<br/>广播 ToolCallEnd"]
    queue{"存在 NextTurn 输入？"}
    stop["Stop Hook 判定"]
    settle["RunSettled"]

    boundary --> prepare
    prepare --> generate
    generate --> tools
    tools -->|"是"| execute
    execute --> persist_tool
    persist_tool --> boundary
    tools -->|"否"| queue
    queue -->|"是"| prepare
    queue -->|"否"| stop
    stop -->|"放行"| settle
    stop -->|"拒绝且未超限"| prepare
```

### 3.1 准备本 Step 的输入

`prepare_step` 从 `TurnModel` 取得本 Turn 固定的模型、Provider、上下文额度和 AgentConfig，再调用 `ContextManager` 组装本次模型输入。

`ContextManager` 生成 `ModelContext`，其中按实际请求顺序保存环境项和消息项：

```text
System
ToolSet
Runtime / Hook 等环境内容
当前有效消息列表
```

工具声明与执行集合在这一步冻结为 `AgentToolSet`。模型看到的声明和随后执行的工具来自同一份快照，避免同一 Step 中途安装或卸载工具造成声明与实际能力不一致。

解析工具声明时使用当前 Agent 的 `enabled_apps` 和工具 schema 预算。核心 coding App 直接声明；Web 和 MCP 这类可选 App 先通过 `app_list / app_get` 发现，调用 `app_set_enabled` 后在下一个 Step 进入声明面。这样工具目录可以很大，实际 schema 仍然可控。

组装同时完成 token 估算和压缩判断。完整输入超过 hard 线时，ContextManager 压缩 Message 条目并重新组装环境项。最终产物写入 `StepInput`：

```rust
struct StepInput {
    model: String,
    provider: Option<Arc<dyn Provider>>,
    context: ModelContext,
}
```

Provider 在请求边界把 `ModelContext` 投影成协议需要的 system、messages 和 tools。工具未注册时，Loop 仍可完成上下文组装，并在生成入口返回明确的模型路由错误。

### 3.2 请求模型并收集输出

`generate_model_output` 发起流式请求。文本和思考增量立即作为 `AgentEvent` 推送给客户端，同时累积到本次响应；工具调用按 `tool_use_id` 分槽，参数片段跨多个 delta 拼接。

模型流结束后形成 `ModelOutput`：

```rust
struct ModelOutput {
    text_response: String,
    thinking: String,
    thinking_signature: Option<String>,
    tool_calls: Vec<PendingToolCall>,
    usage: Option<TokenUsage>,
}
```

`PendingToolCall` 是流式工具调用的半成品：

```rust
struct PendingToolCall {
    id: String,
    name: String,
    args_json: String,
}
```

`args_json` 保持 JSON 字符串，因为模型也是逐字生成参数文本。调用结束后再统一解析。并行工具调用的增量可能交错到达，按 id 分槽可以避免参数写进错误的调用。

Provider 返回真实 usage 后，ContextManager 用实际 token 校准本地估算。`Usage` 事件同时携带真实用量和当前上下文快照，供界面显示。

用量观测还包括 cache read 和 cache creation。ContextManager 在内存中保留最近 64 个样本，`ContextSnapshot` 展示最近 20 条，用于判断上下文组成、工具 schema 和缓存命中随时间的变化。

### 3.3 没有工具调用时

模型给出纯文本回答后，assistant 消息先写入历史。代码里这一步发生在工具判断之前，因为带工具调用的 assistant 消息也要先落盘。

没有工具调用时，Runtime 领取全部 `NextTurn` 输入：

- 队列非空：这些输入按原顺序写入历史，重新生成 `TurnModel`，同一个 Run 继续下一个 Turn。
- 队列为空：执行 `Stop` Hook。Hook 放行后进入 `Completed`，写入 `RunEnded` 并广播 `RunSettled`；Hook 拒绝时把原因作为新输入，继续同一个 Run。

`Stop` Hook 有连续拒绝上限（`MAX_STOP_DENIALS`，当前 3）。超过上限后本次 Run 强制结束，避免检查脚本永久阻止会话收尾。

## 4. 工具批次怎样执行

模型一次可以要求多个工具调用。AgentLoop 把整个批次当成一次 Step 的后半段处理：

```mermaid
flowchart TB
    input["模型给出的 N 个工具调用"]
    parse["解析参数<br/>坏 JSON 直接生成错误结果"]
    permission["PermissionEngine<br/>Allow / Ask / Deny"]
    schedule["按并发声明调度<br/>安全调用并发，独占调用串行"]
    reorder["按原始 tool_use 顺序回正"]
    budget["应用单结果与整批预算<br/>超限正文落盘"]
    persist["合并为一条 ToolResult 消息写入历史"]
    events["逐个广播 ToolCallEnd"]

    input --> parse
    parse --> permission
    permission --> schedule
    schedule --> reorder
    reorder --> budget
    budget --> persist
    persist --> events
```

### 4.1 参数校验先于执行

每个调用的参数先作为 JSON 解析。解析失败的调用不进入工具执行，直接回一条“参数无效（疑似输出被截断）”的错误结果，让模型重新发起该调用。模型输出达到 token 上限时，工具参数经常只剩半截 JSON，执行这种参数比返回错误更危险。

失败调用仍生成对应的 `ToolResult`，保持调用与结果配对完整。

### 4.2 权限与调度

每个可执行调用把工具事实交给 `PermissionEngine`。规则返回 `Deny` 时直接生成拒绝结果；返回 `Ask` 时，Runtime 进入 `WaitingForUser`，通过 `pending_interaction` 等待客户端提交审批。审批完成后再继续执行。

工具声明中的并发属性决定调度方式：

- 安全调用可以进入并发批，最多同时执行 8 个（`MAX_TOOL_CONCURRENCY`）。
- 其余调用串行执行，避免写文件、改共享状态等操作互相竞争。

并发执行返回完成顺序，而模型协议要求工具结果与调用顺序对应。Loop 在写入历史前按原始 `tool_use` 顺序重排结果。

### 4.3 结果整形与持久化

整批工具结果最终写入一条 `ToolResult` 消息，紧跟在包含 `ToolUse` 的 assistant 消息之后。中间插入其他消息会破坏 provider 的配对约束。

结果有三层大小控制：

| 层级 | 限制 | 超限后的结果 |
| --- | --- | --- |
| 单个工具 | `Tool::result_spill_limit_chars`，默认 50,000 字符 | 完整正文写入会话数据目录，正文保留最多 2,000 字符预览和 `ToolArtifactRef` |
| 单条消息总量 | `BATCH_RESULT_BUDGET`，200,000 字符 | 超出剩余额度的结果落盘；预览大小不超过剩余额度 |
| 模型输入 | 上下文管理器按窗口和调用数量公平分配工具结果预算 | 并行批次中的每个结果都保留一部分正文 |

落盘目录是 `sessions/<session_id>/tools/`。同一结果先因单工具上限落盘，随后又触发整批预算时，只缩短预览，已有 `ToolArtifactRef` 继续指向原始全文。

`read_file` 显式豁免单工具落盘和批级落盘：它本身读取的就是完整文件，再把读取结果落盘会让模型在 artifact 之间循环。其它工具读取该 artifact 时仍走正常规则。

历史写入后，每个结果广播 `ToolCallEnd`。工具执行期间的进度通过 `ToolProgress` 发送；这些实时事件供界面展示过程，不进入消息历史。

### 4.4 工具失败与循环保护

`Outcome` 区分三类结果：`Fault`（工具没干成）、`Denied`（被权限或可用集合拦下）、`Done { bad }`（干完了，结果不好）。只有 `Fault` 计入连续失败保护：`Denied` 是用户主动把关，`Done { bad }` 要模型自己根据输出调整策略，两者都不算。

同一 Step 的全部工具调用都是 `Fault` 时，连续失败计数加一；出现任一其它结果时清零。连续失败达到上限（`MAX_CONSECUTIVE_TOOL_FAILURES`，当前 4）后，Loop 先把失败结果写入历史，再结束当前 Run，让模型和用户都能看到失败原因。

## 5. 状态、取消与收尾

### 5.1 三类状态

协议层有三个状态枚举，各自回答不同问题：

| 枚举 | 持有者 | 取值 | 用途 |
| --- | --- | --- | --- |
| `AgentMembershipState` | 成员投影 | `Active`、`Idle`、`Hibernated` | 表示成员是否运行、保留 Runtime，或仅保留身份和历史 |
| `AgentRunState` | `AgentRuntime` | `Idle`、`Running`、`WaitingForUser`、`Settled`、`Cancelled`、`Error` | 控制新输入立即执行还是排队 |
| `Phase` | `AgentLoop` | `Initializing`、`PreparingStep`、`GeneratingModel`、`ExecutingTools`、三个终态 | 向客户端展示当前 Step 的细粒度阶段 |

`Phase` 是执行过程的观测面。代码顺序决定下一步动作，`can_transition` 只负责拦截非法跳转并广播 `PhaseChanged`。

```mermaid
flowchart LR
    init["Initializing"]
    prep["PreparingStep"]
    gen["GeneratingModel"]
    tools["ExecutingTools"]
    done["Completed"]
    cancel["Cancelled"]
    fail["Failed"]

    init --> prep
    init --> cancel
    init --> fail
    prep --> gen
    prep --> done
    prep --> cancel
    prep --> fail
    gen --> tools
    gen --> done
    gen --> cancel
    gen --> fail
    tools --> prep
    tools --> cancel
    tools --> fail
```

### 5.2 取消

每次 Run 启动时，Runtime 从 `session_cancel` 派生一个新的 `cancel`。`abort` 只取消当前 Run，下一轮重新派生令牌；销毁 Session 则取消父令牌，当前 Run 和后续维护任务都会收到信号。

Loop 在三个位置检查取消：

1. 开始新的 Step 之前。
2. 等待模型流的 `select!` 分支。
3. 等待工具批次的 `select!` 分支。

如果模型流已经产出包含 `ToolUse` 的 assistant 消息，取消路径会为未完成的调用补写“已取消”的 `ToolResult`。下一次组装上下文时，每个工具调用仍然有对应结果。

### 5.3 失败与部分结果

模型请求遇到流中断时，已经收到的正文和思考会写成 assistant 消息；Run 以错误结束，界面保留已有内容。上下文超长时，Loop 先校准用量，执行一次同步压缩并重新组装，然后只重发一次。

工具和 Loop 外层都有 panic 隔离。单个工具 panic 会转成一条执行故障结果，整批继续；Loop panic 会进入统一失败收尾，避免 Runtime 永久停在 `Running`。

每个 Run 的终态都会写入 `RunEnded`。`LoopEnd` 在每轮工具批次结束时发送，供 Hook 和扩展观察循环边界；`RunSettled` 只在整个 Run 真正结束时发送一次，成功、取消、失败都一样（终态在 `outcome` 里，失败前的 `Error` 只交代原因），客户端据此恢复输入态。

## 6. 长任务、子 Agent 与 fork

有些工作会超过当前 Step，例如一次长时间运行的 shell 命令，或交给独立 Agent 的代码调查。Session 用 `ExecutionResources` 保存本会话的任务登记、后台命令执行器和文件追踪；`TaskRegistry` 提供统一的查询、输出、停止和完成通知入口。

```mermaid
flowchart TB
    loop_["主 AgentLoop"]
    shell["shell_exec"]
    spawn["spawn_agent"]
    tasks["TaskRegistry<br/>统一任务视图"]
    background["BackgroundTaskManager<br/>后台命令"]
    sub["子 AgentEntry + AgentRuntime"]
    notify["Session 任务通知"]
    main["主 AgentRuntime"]

    loop_ --> shell
    shell --> background
    background --> tasks
    loop_ --> spawn
    spawn --> sub
    sub -.->|"状态按需投影"| tasks
    background --> notify
    sub --> notify
    notify --> main
```

后台命令由 `BackgroundTaskManager` 托管，输出写入会话数据目录。命令完成时，任务通知回到发起它的 Agent；Runtime 通过统一 `deliver` 入口接收通知，需要唤醒时启动新 Run。

子 Agent 是 Session 的正式成员，拥有独立 agent id、消息历史、事件流和 Runtime。主 Agent 通过 `spawn_agent` 创建成员，通过 `send_to_sub_agent` 派遣；子 Agent 的报告作为一条待投递消息回到主 Agent。`TaskRegistry` 查询子 Agent 时读取成员表投影，成员 Runtime 仍是实时状态的来源。

`fork_current` 用于长任务阻塞当前对话的场景。主 Agent 把正在执行的工作转成后台子 Agent，前台主 Agent 回到空闲并继续接收用户输入。队列按投递时机分家：`NextStep` 输入跟随原执行，`NextTurn` 输入留给前台主 Agent。

## 7. 模块和代码落点

| 能力 | 代码符号 | 源文件 |
| --- | --- | --- |
| 执行实体 | `AgentRuntime`、`RuntimeDeps`、`Delivery`、`DeliveryTiming` | `wem-rs/crates/wem-core/src/agent/runtime/agent.rs` |
| Run 循环 | `AgentLoop`、`TurnModel`、`StepInput`、`ModelOutput` | `wem-rs/crates/wem-core/src/agent/runtime/loop_runner.rs` |
| 工具批次 | `PendingToolCall`、`execute_tools`、`reorder_tool_results` | `wem-rs/crates/wem-core/src/agent/runtime/loop_runner.rs`、`wem-rs/crates/wem-core/src/agent/runtime/tool_executor.rs` |
| 上下文 | `ContextManager`、`ModelContext`、`ContextEntry` | `wem-rs/crates/wem-core/src/agent/context/` |
| 成员与会话 | `Session`、`AgentEntry`、`SessionDeps` | `wem-rs/crates/wem-core/src/agent/sessions/` |
| 消息事实 | `AgentMessageLog`、`Message` | `wem-rs/crates/wem-core/src/agent/sessions/agent_message_log.rs`、`wem-rs/crates/wem-protocol/src/message.rs` |
| 模型接入 | `ModelRegistry`、`Provider` | `wem-rs/crates/wem-core/src/agent/provider/` |
| 执行资源 | `ExecutionResources`、`BackgroundTaskManager`、`TaskRegistry` | `wem-rs/crates/wem-core/src/agent/runtime/resources.rs`、`wem-rs/crates/wem-core/src/agent/tasks/` |
| 状态与事件 | `AgentMembershipState`、`AgentRunState`、`Phase`、`AgentEvent` | `wem-rs/crates/wem-protocol/src/event.rs` |

模块职责按执行边界划分：`loop_runner` 编排一次 Run，`tool_executor` 处理工具批次，`context` 负责模型输入，`provider` 负责模型协议，`sessions` 负责成员和会话生命周期，`tasks` 负责跨 Step 的后台对象。AgentLoop 只依赖 `RuntimeDeps` 和当前 Agent 的执行状态，Session 继续管理成员、租约和对外控制面。

## 8. 架构不变量（硬约定）

下面几条在任何情况下都成立。写在这里是为了让后来的人知道哪些东西是故意不在代码里出现的：看到「少了一层」的地方，先回来看这一节，不要顺手补上。

- **一次 Run 恰有一个收口信号。** `RunSettled` 在成功、取消、失败三条路径上都发，且只发一次，终态由 `outcome` 携带；失败前的 `Error` 只交代原因。客户端因此只有一个地方需要等待，不必自己判断刚才的 `Error` 算不算这一轮结束，也不必等事件流关闭才知道跑完了。
- **子 Agent 从不自己造权限引擎。** 主 Agent 出生时创建唯一的 `PermissionEngine`，子 Agent 通过 `new_sub` 和 `from_checkpoint` 的必传参数拿到同一个实例。审批沉淀的 AllowAlways 与 DenyAlways 是会话级事实；子 Agent 手里一旦是副本，一侧做出的决定另一侧就看不见。
