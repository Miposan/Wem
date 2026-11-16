# 架构概览

## 了解 AgentRuntime

AgentRuntime 是一个 agent 的**执行体**：agent 干活时，由它承载运行状态、把一轮对话真正跑起来。它在系统里的位置，相当于操作系统里的进程。

**一个 AgentRuntime 包含以下内容：**

- **配置**：这个 agent 用哪个模型、什么思考档、什么权限档、工作目录在哪、能调哪些工具——它被允许怎么干活。
- **一台上下文管理器**，这个执行体独有、不共享：它的职责是**为下一步生成驱动这一步执行所需的内容**——把 System、ToolSet、Runtime、Hook 和这个 Agent 的有效消息整理成有序 `ModelContext`，超预算时压缩 Message 条目，并做计量。压缩结果写回历史消息流。它随执行体出生、随执行体销毁。
- **一个权限引擎**：判定这次工具调用该不该跑。
- **运行状态**：现在空闲、在跑还是等审批（模型想动某些东西时先停下来问用户）；正在等审批的那次调用；这一轮的取消令牌；排队的输入。这些是它跨轮记住的东西。

后三样都在构造执行体的时候一次就位（上下文管理器、权限引擎由装配处给，它自己不 new 外部依赖）。

不包含在执行体里的有：会话登记表那一行的对外信息——派发时给的名字、一句话摘要、对外可见的状态标记、最近活跃时刻。**身份三件套（id、主还是子、上级是谁）在执行体自己身上**：能不能收用户输入、能调哪些工具、能不能再往下派，都由它判——主与子的权限范围不同，这是执行体的属性。

**它和周围怎么接力。**

- **会话给它活**：会话发起一轮，把这一轮交给执行体；取消这一轮、销毁会话，取消的都是它手上的令牌。
- **它起循环**：执行循环（AgentLoop）每轮新建一个，负责「组装 → 调模型 → 拼工具调用 → 判定 → 执行 → 回填」这条流水线；它自己跨轮活着。
- **工具不由它跑**：工具交给执行链，它只拿结果；过程事件由它推给客户端，事实（这段对话里的消息）落进历史消息流。
- **它能派生同类**：主 agent 可以派出子 agent，子 agent 用同一个类型；主与子的差别由身份（主还是子）加配置共同表达——子 agent 权限受限（典型只读工具集）、不写主视角的历史、不能再往下派。

一句话边界：**它管「这一个 agent 怎么跑」，不管别的 agent、不管会话的生死、不管网络连接。**

## 三个时间单位：轮、loop、步

后文反复用这三个词，先把口径定死：

- **轮（一次 run）**——一次交付的完整生命周期：消息从交付入口进来起，到这次执行落定（发 `RunSettled`）止。一次 run 只起一个 `AgentLoop` 实例；排队并入的消息、超窗重发、压缩，都在这同一个实例里续转，不另起；
- **loop**——就是这个 `AgentLoop` 实例，一次 run 的执行体。「轮」是它在时间上的叫法，「loop」是它在对象上的叫法；
- **步（step）**——loop 里的一次模型调用：从 `prepare_step` 开始，到它要求的工具执行完为止；
- **投递档位里的「本轮」**——「等本轮结束」档的「本轮」指模型这一次回应（不再要工具的那一刻）：消息在那时并入、接着跑，run 直到队列空才落定。正文其余地方的「轮」都指整个 run。

## 先看全景

场景：你在 TUI 输入「帮我修一下失败的测试」，回车。整件事的骨干就是下面这张图——左边是执行实体，中间是循环本体，右边是它调出去的两件事（问模型、跑工具）：

```mermaid
flowchart TB
    rt["AgentRuntime（执行实体：跨轮运行状态 + 待投递队列）"]
    lp["AgentLoop.run()"]
    sm["generate_model_output()<br/>流式解析，边收边拼 PendingToolCall（文本/思考直接广播）"]
    mo["ModelOutput"]
    ex["execute_tools()（tool_executor）"]
    fin["落库、查队列、落定"]
    rt -- "Session.start_chat：校验 → deliver 收下（空闲起一轮、忙入队）" --> lp
    lp -- "prepare_step() → 造 StepInput（ContextManager 组装 + 路由 + 压缩预判）" --> sm
    sm --> mo
    mo -- 模型还要工具 --> ex
    ex -- "结果回灌（重排后）回到 prepare_step" --> lp
    mo -- 没有工具 --> fin
```

再把这一个 run 的一生按时间铺开，三个时间单位的关系就清楚了：

```mermaid
flowchart TB
    deliver["deliver 收下消息<br/>空闲：换新取消令牌、run_generation 加一、起一轮并置 Running<br/>忙：只入队，等 step 边界"]
    prep["PreparingStep<br/>prepare_step()：读配置、定路由、组装上下文"]
    stream["GeneratingModel<br/>generate_model_output()：收流、拼 PendingToolCall"]
    tools["ExecutingTools<br/>判定 → 执行 → 落库，广播 LoopEnd"]
    check{"「等本轮结束」<br/>队列非空？"}
    done["Completed<br/>RunSettled → 收尾回 Idle"]
    deliver --> prep --> stream
    stream -- 有工具调用 --> tools
    tools -- 回到一步 --> prep
    stream -- 没有工具调用 --> check
    check -- 非空，回到一步 --> prep
    check -- 空 --> done
```

图上的每个名字后面都会单独介绍。先把这一轮按步骤走一遍，你就知道它们各自站在哪一步上：

**第 1 步：进入循环。** Session 的 start_chat 做两件事：校验（幂等重试、会话销毁检查）、把消息经执行体的 deliver 入口收下。deliver 内部判忙闲——空闲就投递、换一个新的取消令牌并起 AgentLoop，忙则入队（见「消息入口与排队」节）。每次消息一个新实例，不跨消息复用。（RPC 面的 start_chat_stream 是 SessionManager 的转发壳：load + get + 转发。）

**第 2 步：prepare_step（loop_runner.rs 的 prepare_step）。** 做四件事：

- 锁 runtime 读 agent 配置（模型名、温度、工具白名单、工作目录）——每一步重读，这就是中途 /model 切模型下一步生效的机制
- 从模型注册表解析路由：模型名 → provider 端点。空模型名回退默认模型
- 设置上下文预算：模型的 `ctx` 声明给出窗口上限，再与 `context_limits` 中主/子 Agent 的角色额度取较小值，最后交给 `ContextManager::set_context_budget`
- ContextManager.assemble 组装上下文：先解析环境和工具，生成完整 `ModelContext`；完整估算超过 hard 线时压缩消息并重新组装

产出一个 StepInput：模型、端点和冻结的 `ModelContext`。`ModelContext.entries` 按实际输入顺序保存 Environment 与 Message 两类条目；Provider 在请求边界再把它们投影成 system、messages 和 tools。这个结构在每步组装时定格，同一步里组装计量和实际请求使用同一份输入。

**第 3 步：generate_model_output。** 调 provider 的 stream_generation()，收三种生成事件：文本增量（立即广播 TextDelta，UI 实时渲染）、思考链（Thinking 事件）、工具调用（跨多个 delta 拼参数 JSON，结束后广播 ToolCallBegin）。网络失败走重试（指数退避，重试策略在 retry.rs），带 usage 校准上下文计量。

**第 4 步：没有工具调用，检查队列。** 模型给了纯文本回答，先落库；「等本轮结束」档若排着条目，按序取出来继续跑（模型看到新输入接着干）；队列为空才落定——phase 转 Completed、发 RunSettled，这一轮到此为止。

**第 5 步：有工具调用，进入 execute_tools（见「工具批次执行」节）。** 执行完落库，回到第 2 步——模型看到工具结果，决定继续调用还是收工。

## 全景图上的角色：核心类型

图上的每个位置，背后都是一个类型。一个 agent 要执行，需要包含以下元素（缩进表示归属关系）：

**Session** —— 会话本身：维护历史消息流。一个会话有且只有一个主 agent，其余是干活的子 agent 和后台 bash。

- **AgentRuntime** —— 主 agent，执行实体：身份、配置、权限、上下文、运行状态都挂在它身上。
  - **ContextManager** —— 内存上下文的拥有者。每个 Step 组装前，把 System、ToolSet、Runtime、Hook 和对话消息整理成有序 `ModelContext`；超预算时只压缩 Message 条目，再用 Provider 返回的真实用量校准计量。
  - **AgentRunState** —— 当前 Run 的执行状态，取值 Idle / Running / WaitingApproval / Settled / Cancelled / Error。主 agent 用它做新输入的准入门（Running / WaitingApproval 期间不接受新消息）。成员的生命周期由 `AgentEntry.status` 的 `AgentMembershipState` 表示：Active / Idle / Hibernated / Released。
  - **待投递队列** —— 见「消息入口与排队」一节；名下子 agent 与后台任务的登记在会话的成员表和任务表里。
  - **AgentLoop** —— 一个 loop 的执行体。起 loop 时新建，跑到模型不再要工具为止，跑完即弃，不跨 loop 复用。
    - **StepInput** —— 每步发给模型的东西。模型路由、上下文（组装产物）在采样前收进它，消费即弃。
    - **ModelOutput** —— 模型回来的东西。一次采样解析后的产物：文本回复、思考链、工具调用列表、token 用量。
    - **PendingToolCall** —— 流式响应里累积中的工具调用。参数跨多个 delta 到达，按 tool_use_id 分槽拼接，拼完才可执行。
    - **Phase** —— loop 内每步的阶段标记，取值 Initializing / PreparingStep / GeneratingModel / ExecutingTools 加三个终态。它广播给客户端显示进度，不参与驱动循环；GeneratingModel 的协议值仍是 `streaming_model`。

**依赖** —— daemon 级设施。agent 不拥有它们，但跑起来必需：由 daemon 装配注入，热重载时共享替换。

- **ModelRegistry** —— 模型路由。模型名解析到对应 ProviderConfig 模板；Turn 开始时用模板构造 Provider。
- **AppRegistry** —— 进程级工具目录。按 App 归组已安装的 operation，保存 `ToolSpec` 与来源；每个 Step 再结合白名单和 Agent 角色生成 `AgentToolSet`，模型声明与执行都使用这份快照。`AppView` 也从这里派生，供 `app_list / app_get` 查询。
- **ExecutionResources** —— 单个 Session 私有的运行资源。直接持有 `TaskRegistry`、`ExecManager`、`BackgroundTaskManager` 和 `FileReadTracker`，再由执行链注入 `ToolContext`；工具目录不负责创建或转交这些对象。
- **PermissionEngine** —— 权限引擎。deny / ask 规则加危险路径保护，bypass 模式下 deny 规则仍然拦截。
- **HookEngine** —— 生命周期钩子。PreToolUse 与 PostToolUse 两个时机，热重载生效。
- **TaskRegistry** —— 单个 Session 的长期对象控制面，由该 Session 的 `ExecutionResources` 直接持有。统一登记本会话的后台命令、持久进程、子 Agent 和未来 App 复杂对象，提供状态、进度、输出、停止和完成通知。
- **AgentStats** —— 全局统计。跨会话累计步数、token 用量、工具调用次数。

一进一出就是一步：造一个 StepInput 发给模型，取回一个 ModelOutput；有工具调用就执行、结果放回上下文再来一步，没有就结束。

下面逐个介绍这些角色。从「谁在干活、对话存在哪」开始。

## 会话：Session

**Session** 是一个会话在程序里对应的对象，干两件事：

- **管人**——一个会话默认有一个主 agent 干活；活多的时候派几个子 agent 帮忙，长命令扔到后台跑。谁在干活、谁闲着、谁太久没用被删掉省内存，都是它记着。
- **记事**——对话本身也归它保管。会话的 id 就是数据库里存历史用的钥匙；界面上实时跳出来的文字从它这里发出去；程序重启后要接着聊，按它把历史从数据库一条条读回来。

它的字段、方法分组、成员登记表的规则、工具箱的装配约定、以及它和数据库两张表的关系，这里不重复。

**消息历史在代码里有一个对象：AgentMessageLog**（sessions/agent_message_log.rs）。一份历史 = 表里键相同的全部 Message，键是会话 id 或子 agent 的 id。追加、重放、索引、时间筛选、分页、检索和删除都是它的方法；`MessageIndex` 是可由消息列表重建的辅助索引。

## 执行实体：AgentRuntime

AgentRuntime 是执行实体，agent 在代码里的对应物，实现在 runtime/agent.rs。它持有跨轮的运行状态：身份、配置、权限引擎、上下文管理器、待投递队列、取消令牌、审批与提问的等待槽、幂等去重。

```rust
struct AgentRuntime {
    id: String,                               // 会话内唯一身份（主 agent 恒为 "main"）
    kind: AgentKind,                          // Main | Sub（主/子同型）
    parent: Option<String>,                   // 派发者 id（Sub 用；Main 为 None）
    config: AgentConfig,                      // agent 能力：模型、工具白名单、工作目录…
    permission: Arc<Mutex<PermissionEngine>>, // 权限引擎
    context_manager: Arc<Mutex<ContextManager>>, // 上下文管理器（user_context 也归它）
    state: AgentRunState,                          // 当前 Run 的执行状态（取值见「三个状态枚举」节）
    pending_approval: Option<PendingApproval>,// 等待审批的工具调用（oneshot 传决定）
    pending_question: Option<PendingQuestion>,// 等待回答的提问（ask_user）
    pending: VecDeque<PendingMessage>,        // 待投递队列：消息带档位排队，等 step 边界
    cancel: CancellationToken,                // 当前轮的取消令牌——每轮 start 换新
    session_cancel: CancellationToken,        // 会话级令牌（后台维护任务挂它；destroy 取消）
    active_request_id: Option<String>,        // 幂等键：同一 request_id 的重发不重复开工
    recent_request_ids: VecDeque<String>,     // 近期的 request_id 去重窗口
    run_generation: u64,                      // 执行代数：迟到的收尾只清自己那代的状态
    deps: RuntimeDeps,                        // 执行资源（构造时注入；run 用它起 AgentLoop）
}
```

归属关系由 Session 的成员表表达；落盘键（流 id）放在 AgentLoop 字段里；子 agent 的长期登记放在成员表与 agents 表。AgentRuntime 只保留执行这个身份所需的运行状态。

**执行资源经 RuntimeDeps 注入**（registry / tools / hooks / stats / event_tx / persist_fn），AgentRuntime::run 用它自己起 AgentLoop——不靠外部装配。run 是关联函数——它不知道自己被哪个 Arc<Mutex></mutex> 包着，调用方传入；子 agent 的「回待机收尾」经 on_done 回调注入，主 agent 无。

关键设计：取消令牌挂在 runtime 上、每轮替换。CancellationToken 一次取消即永久生效——挂在会话上的话，中断一次整条会话就废了。

主/子设定：一个 session 有且只有一个主 agent，它就是常驻的 AgentRuntime；子 agent 由主 agent 派发或 fork 出生，进子 agent 池——干完一轮回待机、空闲休眠、需要时唤醒，直到被释放。子 agent 权限受限（典型只读工具集）、结果只交回启动者、不能再往下派。子 agent 复用同一类型，差异收进 config 与权限。

**身份三件套**——主与子差别的判据，已接线到池的出生流程：`id`（会话内唯一，主 agent 恒为 "main"）、`kind`（Main | Sub——谁能收用户输入、谁能派发的判据，也是树状约束的执法依据）、`parent`（Sub 记派发者，Main 为 None；结果交回与树状管理靠它）。

构造约定：AgentRuntime::new 写死 main / Main / None，用于主 agent；子 agent 走专门的构造路径——派发建新上下文、fork 从主 agent 快照改身份。权限差异不需要新标识：受限工具集走 config.allowed_tools，不写主历史走输出端配置，既有机制就能表达，这正是主/子同型的意图。

## 上下文管理器：ContextManager

内存上下文的拥有者：每个 Step 组装前，它把环境项和消息按实际输入顺序整理成 `ModelContext`。System、ToolSet 固定在消息前缀；Runtime 更新和 Hook 保持注入位置。超预算时压缩 Message 条目，再用 Provider 真实用量校准计量。

## loop 执行体：AgentLoop

一个 loop 一个实例：起 loop 时新建，跑到模型不再要工具为止，跑完即弃。跨 loop 的计量、审批和队列放在 AgentRuntime 上；本实例持有本 Session 的执行资源、本轮取消令牌、事件发送端和编辑快照状态（`snapshot_state`——改文件前先把原文存一份、好退回；它与实例同生命周期）。

## Turn 配置与单步输入：TurnModel / StepInput / ModelOutput

`TurnModel` 在用户的一轮请求开始时创建，冻结本 Turn 的模型、Provider、上下文预算和 AgentConfig。Turn 内的所有 Step 共用它；运行中修改配置只影响下一个 Turn。

```rust
struct TurnModel {
    model: String,
    provider: Option<Arc<dyn Provider>>,
    context_budget: Option<u32>,
    agent_config: AgentConfig,
}

struct StepInput {
    model: String,
    provider: Option<Arc<dyn Provider>>,
    // 给模型什么（ContextManager 组装产物整体收进来）
    context: ModelContext,                      // 有序 Environment / Message 条目
}
```

`StepInput` 每步采样前组装、消费即弃。它只装 ContextManager 产出的完整上下文；Provider 的模型、温度、thinking 和连接参数已经写入本 Turn 构造的 `ProviderConfig`，不随每个 Step 重复传递。

`ModelOutput` 是「模型回来的东西」，一次采样解析的最终产物，定义在 `loop_runner.rs` 的 `struct ModelOutput`（搜这个符号即到）：

```rust
struct ModelOutput {
    text_response: String,                  // LLM 的文本回复
    thinking: String,                       // 思考链全文（工具轮必须回传，见 message.rs 头注释）
    thinking_signature: Option<String>,     // 思考签名（Anthropic 系；落盘后原样回传）
    tool_calls: Vec<PendingToolCall>,       // LLM 请求的工具调用（可能多个）
    usage: Option<TokenUsage>,              // 本次调用的 token 用量（校准 + 界面用量显示）
}
```

两个类型一进一出，把「一次模型调用」封装成了干净的边界。循环的每一步就是：造一个 StepInput → 拿一个 ModelOutput → 决定要不要再来一步。

## 工具调用对象：PendingToolCall

流式响应里，工具调用的参数跨多个 delta 拼接，所以需要一个「半成品」累积到拼接完成。它就是 `loop_runner.rs` 的 `PendingToolCall`：

```rust
pub(crate) struct PendingToolCall {
    pub(crate) id: String,          // tool_use_id：工具结果与调用配对的钥匙
    pub(crate) name: String,        // 工具名称
    pub(crate) args_json: String,   // 参数 JSON 字符串（跨多个 delta 片段拼接）
}
```

为什么需要它单独成类型，见「工具批次执行」节的深坑——deepseek 并行流下工具调用交错到达，靠它按 id 分槽，才不会把参数张冠李戴。

## 三个状态枚举：Phase、AgentMembershipState 与 AgentRunState

先澄清控制流：循环不是状态机驱动的，下一步做什么由代码顺序和分支决定，见「先看全景」一节的 loop 结构。枚举是状态的可观测面，不参与驱动：Phase 标记循环内部的细粒度阶段并广播给客户端；AgentMembershipState 标记成员生命周期；AgentRunState 标记当前 Run 的执行状态，后者控制谁可以开工。它们定义在协议层 event.rs：

```rust
/// 成员生命周期（AgentEntry 持有）
enum AgentMembershipState { Active, Idle, Hibernated, Released }

/// 当前 Run 的执行状态（AgentRuntime 持有，控制谁可以开工）
enum AgentRunState { Idle, Running, WaitingApproval, Settled, Cancelled, Error }

/// AgentLoop 内部阶段，经 PhaseChanged 事件发送到本 Agent 的事件流
enum Phase { Initializing, PreparingStep, GeneratingModel,
             ExecutingTools, Completed, Cancelled, Failed }
```

Phase 的推进带守卫，转换受一张有向图约束，实现是 loop_runner.rs 的 can_transition。比如从 ExecutingTools 只能回到 PreparingStep 再来一步，或者进终态，不能直接跳 Completed。守卫的作用是拦截非法跳转，防止流程被绕过，转换时机仍由循环代码顺序决定。这张图是循环合法路径的静态描述：

```rust
// 允许的转换（can_transition 的全文；from == to 恒真，未列入）
(Initializing, PreparingStep)
| (Initializing, Cancelled) | (Initializing, Failed)
| (PreparingStep, GeneratingModel)
| (PreparingStep, Completed) | (PreparingStep, Cancelled) | (PreparingStep, Failed)
| (GeneratingModel, ExecutingTools)
| (GeneratingModel, Completed) | (GeneratingModel, Cancelled) | (GeneratingModel, Failed)
| (ExecutingTools, PreparingStep)   // 工具执行完 → 回 PreparingStep 再来一步
| (ExecutingTools, Cancelled) | (ExecutingTools, Failed)
```

设计取舍：直接用协议层的 Phase，不设独立的内核枚举，避免重复类型和样板转换。这是源码注释的原话。

## 取消：令牌跟随轮次

场景：模型正在跑一个 5 分钟的 shell 命令，你按 Ctrl+C。

```mermaid
flowchart TB
    tui["TUI 发 abort RPC"]
    sm["SessionManager::abort_session（转发壳）"]
    s["Session::abort"]
    cancel["runtime.cancel.cancel()"]
    p1["检查点一：每个 loop 开始"]
    p2["检查点二：流式 select（generate_model_output）"]
    p3["检查点三：工具执行 select（execute_tools）"]
    end_["中断收尾"]
    tui --> sm --> s --> cancel
    cancel --> p1
    cancel --> p2
    cancel --> p3
    p1 --> end_
    p2 --> end_
    p3 --> end_
```

三个检查点是取消落到代码上的三个位置：任一处在等的时候，取消一到就立刻走收尾，不让 loop 继续往下推。

关键设计：**取消令牌挂在 runtime 上，每轮 start_chat_stream 换新的**。CancellationToken 是一次性信号，cancel 之后永久生效——挂在会话上的话，第一次 Ctrl+C 之后后续所有对话一起步就检查到「已取消」直接退出，中断一次会话就废了。所以取「这一轮」的语义：abort 中止当前轮，下一轮换新令牌，会话继续用。

中断时还有一个补偿：如果 assistant 消息已经带着 ToolUse 落了盘（模型发起了调用但工具还没执行），loop 补一条「已取消」的 ToolResult。否则历史里留下孤儿 ToolUse，下次组装上下文时 Anthropic 端点直接 400（Anthropic 要求每个 tool_use 都有对应的 tool_result）。

## 工具批次执行

场景：模型一次返回三个调用——读文件 A、读文件 B、跑一条 grep。

```mermaid
flowchart TB
    in["一批工具调用（模型一次给出 N 个）"]
    s1["① 截断防御：args 解析失败 → 不执行，直接产出错误 ToolResult"]
    s2["② 权限判定：Deny 拦下 ／ Ask 挂起等审批（PermissionRequired）／ Allow 放行<br/>bypass 下 deny 与危险路径仍拦截"]
    s3["③ 执行：连续的只读工具并入并发批（上限 8），写工具串行 → 完成序"]
    s4["④ 同序回正：按原始调用序重排（Anthropic 要求 tool_result 与 tool_use 同序）"]
    s5["⑤ 落库：整批结果合并成一条 user 消息写入历史流；每个结果发 ToolCallEnd"]
    in --> s1 --> s2 --> s3 --> s4 --> s5
```

**截断防御（先于一切）。** 每个调用的 args 先试 parse：解析失败的不执行，直接产出一条错误 ToolResult（「参数无效，疑似输出被截断」）。场景：模型输出被 token 上限截断，参数是半截 JSON——执行它结果不可预期，判错回传让模型重发更干净。这个检查覆盖全部协议，因为半截 JSON 必然 parse 失败，不用去跟踪各家 finish_reason 的差异。判错的调用也产出 ToolResult，配对不破。

**权限检查。** 每个调用过 PermissionEngine：bypass 模式下 deny 规则和危险路径仍然拦截。Ask 决定广播 PermissionRequired 事件给客户端，loop 挂起等审批（oneshot channel）；用户的选择经 apply_approval 落规则。

**并发执行。** 只读工具并行（buffer_unordered，上限 8——同批次读 5 个文件不该串行等 5 倍时间），写工具串行。执行返回完成序。

**同序回正。** Anthropic 协议要求 tool_result 与 tool_use 同序。并发返回的是完成序，reorder_tool_results 按原始调用序排回来。这不是理论风险——deepseek 的 anthropic 端点实测严格校验顺序，乱序直接 400。

**落库。** persist_tool_results 把整批结果合并成一条 user 消息（与 assistant 的 ToolUse 一一对应相邻——Anthropic 要求全部 tool_result 在紧跟的下一条 user 消息里，不能拆多条），经 persist 回调写进历史消息流，同时每个结果发 ToolCallEnd 事件。结果的大小有三道限制，都为了不把上下文预算撑爆：

| 限制                     | 阈值                                               | 超了怎么办                                                               |
| ------------------------ | -------------------------------------------------- | ------------------------------------------------------------------------ |
| 单个工具的结果           | 40,000 字符（`Tool::max_result_chars` 的默认值） | 全文写进会话数据目录，正文保留预览，结构化 artifact 引用记录完整文件     |
| 同一条消息里全部结果加总 | 200,000 字符（`BATCH_RESULT_BUDGET`）            | 从超出那一刻起，后续结果逐个落盘，各留头 2,000 字符预览                  |
| 界面显示的摘要           | ——                                               | 只显示工具自报的一行（`Tool::summary`）；工具没实现就从正文截 200 字符 |

成功与失败结果同样对待：失败的 shell_exec 输出可能是上 MB 的编译错误墙，只截成功的话一次失败就能塞满窗口。落盘目录是 `sessions/<会话 id>/tools/`，随会话销毁清理，每个会话最多留 100 个文件，超出按修改时间淘汰最旧的。上下文出口再按同一条消息里的结果数量公平分预算，避免第一个大结果吞掉并行批次中其余结果的正文。

## loop 边界事件

工具批次完成处广播 LoopEnd；整个运行真正结束广播 RunSettled。为什么是两个事件：RunSettled 之前 loop 可能自己再转起来（自动压缩触发、排队消息续跑），LoopEnd 给 hook 与扩展提供每个循环的边界信号，UI 忽略它。落定的条件是「模型不再要工具、且『等本轮结束』队列为空」；取消与 Stop hook 强制结束走同一条收尾。UI 只消费 RunSettled 恢复输入态。语义对齐 Pi 的 agent_end / agent_settled。

## 后台任务

场景：模型跑 cargo test，预计 10 分钟，它选了 run_in_background。

shell_exec 立即返回任务 id，模型继续干别的。BackgroundTaskManager（exec/background.rs）托管进程：输出落文件，完成时经任务通知通道触发常驻循环 watch_background_tasks——广播 SystemNotice（UI 提示条「任务 xxx 完成」），并把完成通知经投递入口送回发起这个任务的 agent，由它续起新 loop 让模型消化结果。

后台 bash 与子 agent 不是一个东西——前者哑进程、后者智能执行体——但托管、通知、回流机制两者共用。

## 消息入口与排队

消息进系统的路只有一条：**会话校验并路由，执行体的 `deliver` 收下**。不管它来自谁——用户、子 agent 交回、系统通知。

```mermaid
flowchart TB
    src["RPC / 内部产生方"]
    sess["Session：校验（会话在不在、附件能不能物化）+ 路由（这条给哪个 agent）"]
    deliver["AgentRuntime::deliver(message, timing) —— 唯一入口"]
    idle["空闲 → 投递（进窗口 + 落流）并起一轮"]
    busy["忙 → 入队，等 step 边界"]
    src --> sess --> deliver
    deliver --> idle
    deliver --> busy
```

```rust
/// 唯一入口：收下一条待投递的消息。进来先入队，再看自身状态——
/// 空闲就投递并起一轮；忙就挂着，等 step 边界。
pub async fn deliver(
    runtime: &Arc<Mutex<Self>>,
    session_id: &str,
    delivery: Delivery,   // 消息 + 投递档位 + 幂等键 + 完成回调 + 是否唤醒
) -> Delivered;           // Queued(排队位置) | Started(已起一轮)
```

这条链押着三件事：

**一、判忙闲从入口移进执行体。** 会话不需要探执行体跑到哪一步；「空闲还是忙」是执行体内部的一条规则——原来的几条入口各自判断忙闲，现在合并成这一条。

**二、来源不影响路径。** 用户说的、子 agent 报的、系统通知的，都从 `deliver` 进。来源之间的差别只剩两处——投递档位（能否并入当前轮）和要不要唤醒，它们随消息自己走。

**三、没有直插。** 任何要进窗口的东西都必须过队列、等边界。

**会话那层留两件事**：校验（会话活着、附件能物化）和路由（用户默认主 agent，子 agent 交回给上级）。两件都只需要成员表，不看执行体内部。

## fork：忙时让位

主 agent 正在跑一个十分钟的任务，用户说话了。上一节的队列保证消息不丢，但有一类说话等不起：用户想问个无关的问题、想发起另一件事。产品要求是「说话必应答」——长任务不能堵住对话。

解法是把对话与执行拆开：对话只有一条（历史消息流），执行可以有多个。主 agent 调 `fork_current` 工具让位——它手头的执行封装成一个 Sub agent 转到后台继续，前台空出来应答新输入。用户看到的仍是同一条流、同一个应答者；前后台调度是实现细节，不暴露成「多个聊天对象」。

三个相邻动作的分界：

| 动作           | 语义               | 什么时候用                           |
| -------------- | ------------------ | ------------------------------------ |
| 排队（上一节） | 消息等待，执行不动 | 消息是给正在跑的任务的（补充、纠正） |
| fork           | 执行让位，任务继续 | 消息等不起，需要立刻应答             |
| abort          | 执行取消，任务消失 | 用户明说「停下」                     |

**队列迁移**：队列挂在执行实体（AgentRuntime）上，fork 时按档位分家——「并入当前轮」的条目随 Sub 走（即时纠正是给那份执行的），「等本轮结束」的留在前台主 agent（等的是下一个 run）。

## 模块边界（谁管什么）

代码级模块职责：

| 模块                     | 职责边界                                                                                                                                      |
| ------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------- |
| loop_runner              | 循环本体：loop 编排、事件发送、取消响应、失败保护                                                                                             |
| tool_executor            | execute_tools：权限检查、并发执行、重排                                                                                                       |
| Session / SessionManager | Session 起 loop 编排；Manager 集合与装配（RPC 面转发壳在 Manager）                                                                            |
| session/manager          | 事件落库（persist 回调）、runtime 状态（令牌、配置）                                                                                          |
| context/*                | 一切组装相关：prompt（文案模板）、历史视图、压缩、计量。loop 只调 assemble 拿 StepInput                                                       |
| provider/*               | 模型域：协议适配 + registry（模型路由，原 model_registry.rs）+ retry（流式重试）；tools/mcp 为外部工具来源（原 agent/mcp.rs）——三处同批归域 |
| endpoints                | 端点装配：产品配置（[agent] 段 + providers 列表）合流成 ProviderConfig 模板与 ModelRegistry——provider 模块的注入口，daemon 启动与热重载共用 |

### 对象结构

对象收拢——每个对象一句话职责，不重叠：

| 对象                               | 是什么                           | 管什么                                                                                                | 明确不管             |
| ---------------------------------- | -------------------------------- | ----------------------------------------------------------------------------------------------------- | -------------------- |
| **DaemonState**              | daemon 进程共享态                | SessionManager 引用 + audio 配置                                                                      | 不碰业务逻辑         |
| **Session**                  | 会话（自足）                     | 起 run 编排 + 子 agent 池 + 审批/查询/压缩 + 后台回流注入（SessionDeps 注入共享依赖）                 | 不做 loop 内部步骤   |
| **SessionManager**           | 薄中枢                           | 会话集合与生命周期 + 装配（SessionDeps）+ 全局操作（reload/models/stats）                             | 不做会话内部编排     |
| **ExecutionResources**       | Session 私有执行资源             | 持有本会话的任务、进程、后台任务和文件追踪，向 AgentLoop 注入                                         | 不负责工具声明与安装 |
| **Session + ContextManager** | 数据侧                           | 历史消息流、上下文组装                                                                                | 不管执行             |
| **AgentRuntime**             | 执行实体（「agent」，主/子同型） | 身份、待投递队列、取消令牌、运转状态（run）、AgentEventStream 与落定判断；历史经 AgentMessageLog 读取 |                      |
| **AgentLoop**                | loop 执行体                      | 一段模型连续决策，spawn 后自灭                                                                        | 无身份、无跨步状态   |

## 长期方向

loop_runner 现在千余行一层。Pi 的切法是裸循环（agent-loop.ts，无状态）和会话编排（harness/，状态与持久化）分两层；下次大动 loop 时照这个方向拆。
