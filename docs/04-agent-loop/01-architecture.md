# 04 · 架构概览

## 了解AgentRuntime

AgentRuntime 是一个 agent 的**执行体**：这个 agent 干活的时候，由它承载运行状态、把一轮对话真正跑起来，其可以类比于操作系统中的进程。


**一个AgentRuntime包含以下内容：**

- **配置**：这个 agent 用哪个模型、什么思考档、什么权限档、工作目录在哪、能调哪些工具——它被允许怎么干活。
- **一台上下文管理器**，这个执行体独有、不共享：它的职责是**为下一步生成驱动这一步执行所需的内容**——把各种输入（这个 agent 视角下的历史、环境信息、工具声明、系统提示、上下文策略）组装成这次模型调用要发出去的东西，超预算时压缩，并做计量。压缩结果写回会话的事件流。它随执行体出生、随执行体销毁。
- **一个权限引擎**：判定这次工具调用该不该跑。
- **运行状态**：现在空闲、在跑还是等审批；正在等审批的那次调用；这一轮的取消令牌；排队的输入。这些是它跨轮记住的东西。

后三样都在构造执行体的时候一次就位（上下文管理器、权限引擎由装配处给，它自己不 new 外部依赖）。

不包含在执行体里的有：会话登记表那一行的对外信息——派发时给的名字、一句话摘要、对外可见的状态标记、最近活跃时刻。**身份三件套（id、主还是子、上级是谁）在执行体自己身上**：能不能收用户输入、能调哪些工具、能不能再往下派，都由它判——主与子的权限范围不同，这是执行体的属性。

**它和周围怎么接力。**

- **会话给它活**：会话发起一轮，把这一轮交给执行体；取消这一轮、销毁会话，取消的都是它手上的令牌。
- **它起循环**：执行循环（AgentLoop）每轮新建一个，负责「组装 → 调模型 → 拼工具调用 → 判定 → 执行 → 回填」这条流水线；它自己跨轮活着。
- **工具不由它跑**：工具交给执行链，它只拿结果；过程事件由它推给客户端，事实（消息、轮次开始与结束）落进会话的事件流。
- **它能派生同类**：主 agent 可以派出子 agent，子 agent 用同一个类型；主与子的差别由身份（主还是子）加配置共同表达——子 agent 权限受限（典型只读工具集）、不写主视角的历史、不能再往下派。

一句话边界：**它管「这一个 agent 怎么跑」，不管别的 agent、不管会话的生死、不管网络连接。**


## 先看全景

场景：你在 TUI 输入「帮我修一下失败的测试」，回车。整件事的骨干就是下面这张图——左边是执行实体，中间是循环本体，右边是它调出去的两件事（问模型、跑工具）：

```text
AgentRuntime（执行实体：状态容器 + 将来的队列/后台任务）
   │ Session.start_chat：检查 state、换 cancel 令牌、AgentRuntime::run 起 AgentLoop
   ▼
AgentLoop.run()
   │ prepare_step() → 造 StepInput（ContextManager 组装 + 路由 + 压缩预判）
   ▼
stream_model_response() ──流式解析──▶ 边收边拼 PendingToolCall
   │                                     （文本/思考直接广播）
   ▼
ModelOutput ──模型还要工具吗？──▶ execute_tools()（tool_executor）
   │                                   │
   └──没有工具──▶ 落库、发事件、终止      └──结果回灌（重排后）→ 回 prepare_step
   （Phase 沿有向图推进，AgentState 由 Session 置位）
```

图上的每个名字后面都会单独介绍。先把这一轮按步骤走一遍，你就知道它们各自站在哪一步上：

**第 1 步：进入循环。** Session 的 start_chat 做三件事：校验（幂等重试、会话销毁检查）、把消息经执行体的 deliver 入口收下（空闲起一轮、忙则入队，见「消息入口与排队」节）、为新一轮换一个取消令牌并起 AgentLoop。每次消息一个新实例，不跨消息复用。（RPC 面的 start_chat_stream 是 SessionManager 的转发壳：load + get + 转发。）

**第 2 步：prepare_step（loop_runner.rs 的 prepare_step）。** 做四件事：

- 锁 runtime 读 agent 配置（模型名、温度、工具白名单、工作目录）——每轮重读，这就是中途 /model 切模型下一轮生效的机制
- 从模型注册表解析路由：模型名 → provider 端点。空模型名回退默认模型
- 设置上下文窗口：模型的 ctx 声明（wem.json 里模型条目的 ctx 字段）覆盖全局默认 200k，调 ContextManager::set_window_for_model
- ContextManager.assemble 组装上下文：预算预判（估算超阈值先压缩再组装）、system prompt（模板加环境快照）、历史消息视图、工具定义

产出一个 StepInput：模型、端点、system、消息列表、工具定义。这个结构在每步组装时定格——同一步里组装计量和实际请求对着同一个端点，热重载落在中途时不会错位。

**第 3 步：stream_model_response。** 调 provider 的 stream()，收三种流式事件：文本增量（立即广播 TextDelta，UI 实时渲染）、思考链（Thinking 事件）、工具调用（跨多个 delta 拼参数 JSON，结束后广播 ToolCallBegin）。网络失败走重试（指数退避，重试策略在 retry.rs），带 usage 校准上下文计量。

**第 4 步：没有工具调用就结束。** 模型给了纯文本回答，落库、发 LoopEnd 加 RunSettled、phase 转 Completed。

**第 5 步：有工具调用，进入 execute_tools（见「工具批次执行」节）。** 执行完落库，回到第 2 步——模型看到工具结果，决定继续调用还是收工。

**循环不限步数，靠模型不再调用工具自然结束。** 这是刻意的：编码任务常常要十几轮读写文件，硬上限会截断正常工作。防失控靠「连续失败保护」：连续 4 轮工具调用全部失败（权限拒绝不算——用户把关是正常的）就终止，防止模型死循环烧 token。每个 ToolCallEnd 事件里带结果，UI 上工具卡显示红点，用户能看到模型在撞墙。

## 全景图上的角色：核心类型

图上的每个位置，背后都是一个类型。一个 agent 要执行，需要包含以下元素（缩进表示归属关系）：

**Session** —— 会话本身：维护 session_events 事件流表。一个会话有且只有一个主 agent，其余是干活的子 agent 和后台 bash。

- **AgentRuntime** —— 主 agent，执行实体：身份、配置、权限、上下文、运行状态都挂在它身上。
  - **ContextManager** —— 内存上下文的拥有者。每个 step 组装前，把消息、系统提示、环境注入合成本次要发给模型的上下文；超预算时压缩，每轮用 provider 返回的真实用量校准计量。
  - **AgentState** —— agent 的运行状态，取值 Idle / Running / WaitingApproval / Hibernated / Completed / Error。主 agent 用它做新输入的准入门（Running / WaitingApproval 期间不接受新消息）；子 agent 的 Hibernated 是休眠（销毁 runtime、状态在事件流），派活时从流重放唤醒。
  - **待投递队列与后台任务表** —— 见「消息入口与排队」一节；加上名下后台任务（Sub agent 与 bash）的登记表。
  - **AgentLoop** —— 一个 loop 的执行体。起 loop 时新建，跑到模型不再要工具为止，跑完即弃，不跨 loop 复用。
    - **StepInput** —— 每步发给模型的东西。模型路由、上下文（组装产物）在采样前收进它，消费即弃。
    - **ModelOutput** —— 模型回来的东西。一次采样解析后的产物：文本回复、思考链、工具调用列表、token 用量。
    - **PendingToolCall** —— 流式响应里累积中的工具调用。参数跨多个 delta 到达，按 tool_use_id 分槽拼接，拼完才可执行。
    - **Phase** —— loop 内每步的阶段标记，取值 Initializing / PreparingStep / StreamingModel / ExecutingTools 加三个终态。它广播给客户端显示进度，不参与驱动循环。

**依赖** —— daemon 级设施。agent 不拥有它们，但跑起来必需：由 daemon 装配注入，热重载时共享替换。

- **ModelRegistry** —— 模型路由。模型名解析到端点 provider，带默认模型与各模型的窗口声明。
- **ToolRegistry** —— 工具注册表。按白名单过滤，生成发给模型的工具定义，执行时按名查找。
- **PermissionEngine** —— 权限引擎。deny / ask 规则加危险路径保护，bypass 模式下 deny 规则仍然拦截。
- **HookEngine** —— 生命周期钩子。PreToolUse 与 PostToolUse 两个时机，热重载生效。
- **AgentStats** —— 全局统计。跨会话累计步数、token 用量、工具调用次数。

一进一出就是循环的一圈：造一个 StepInput 发给模型，取回一个 ModelOutput；有工具调用就执行、结果放回上下文再来一圈，没有就结束。

下面逐个介绍这些角色。从「谁在干活、对话存在哪」开始。

## 会话：Session

**Session** 是一个会话在程序里对应的对象，干两件事：

- **管人**——一个会话默认有一个主 agent 干活；活多的时候派几个子 agent 帮忙，长命令扔到后台跑。谁在干活、谁闲着、谁太久没用被删掉省内存，都是它记着。
- **记事**——对话本身也归它保管。会话的 id 就是数据库里存历史用的钥匙；界面上实时跳出来的文字从它这里发出去；程序重启后要接着聊，按它把历史从数据库一条条读回来。

**家当清单——六个字段，每个回答一个问题**：

| 字段           | 是什么           | 为什么需要它                                                   |
| -------------- | ---------------- | -------------------------------------------------------------- |
| id             | 会话身份         | 也是数据库里存这段对话历史用的钥匙                             |
| workspace      | 属于哪个项目目录 | 全局助手没有归属（None），不进项目列表                         |
| session_cancel | 销毁开关         | 关掉会话时按它通知全体成员停手。成员共享同一个开关，不用挨个找 |
| agents         | 成员登记表       | 会话的核心数据，下面单独讲                                     |
| event_tx       | 事件广播通道     | 界面上实时跳出来的文字从这里发出去                             |
| exec           | 工具箱           | 数据库、模型表、工具表、统计……见下文 ExecContext             |

```rust
pub struct Session {
    pub id: String,                          // 身份 + 数据库存历史的钥匙
    pub workspace: Option<String>,           // 项目归属（None = 全局助手）
    pub session_cancel: CancellationToken,   // 销毁开关（全体成员共享）
    agents: Arc<DashMap<String, AgentEntry>>, // 成员登记表
    event_tx: broadcast::Sender<AgentEvent>, // 事件广播通道
    exec: ExecContext,                       // 工具箱（装配时注入）
}
```

方法全在 session.rs 一个文件里，按四组分栏：**执行**（start_chat 发起一轮回复、abort 打断、审批路由、手动压缩、inject_and_start 让子 agent 和后台命令的结果进入主 agent 上下文）、**查询与设置**（看消息、改模型、改思考档位）、**子 agent 池**（派发、克隆、休眠唤醒、释放、通信）、**构造与基础**（建会话、取主 agent、查全景）。

**成员登记表——会话的核心数据**。一张所有线程都能安全并发读写的哈希表，主 agent 和全部子 agent 平铺在同一张表里，各自的 id 作键，主 agent 恒为 "main"。每行四个字段：

- runtime：干活的运行时对象。为 None 表示休眠——对象删掉省内存，历史留在数据库，下次派活时照着历史重新建一个；主 agent 永远不休眠
- summary：任务摘要（列表展示用）
- status：外部干预的标记。它和 runtime 内部的执行状态是两回事：执行状态记录干活的过程，这个标记记录外部做过什么——比如「中途被取消」，收尾代码看它决定不按正常完成处理
- last_active：最近活跃时间（空闲太久转休眠的判断依据）

主 agent 建会话时入表、没有任何删除路径，所以表永远非空——取主 agent 的方法敢直接取（取不到只可能是内存坏了，理由注释在代码里）。把成员表放在 Session 而非主 agent 上的直接收益：查全景、找审批挂起者、空闲扫描、销毁取消，全部直接读写这张表，不经过主 agent 的锁——主 agent 的锁只留给执行本身。

**配置的持久真相在事件流的 Meta 里**，主会话与子 agent 用同一套机制：出生时写第一条 Meta（替代内存快照）；运行期改模型、改思考档位追加一条 Meta；恢复会话、唤醒子 agent、物化建索引行，都取流里最后一条 Meta。Session 不再保存配置副本——内存里只有 runtime 的活配置（工作副本），持久真相只有流一个。

**工具箱——ExecContext**（sessions/exec_context.rs）。会话干活需要的外部资源：数据库连接、模型表、工具表、hooks、统计器、子 agent 池的两个参数、全局事件汇总通道、工具回调接口。建会话时由 SessionManager 一次性打包注入，之后会话用自己的这份，不再回头找管理员。改配置（热重载）不换箱子、只换箱子里的内容，所有会话立刻读到新值。

**SessionManager——管所有会话的账本**。会话自己的事 Session 答；它只管四件：会话的建、查、恢复、销毁（集合与生命周期）；装配（把工具箱打进每个新会话）；全局操作（改配置、列模型、看统计）；两个常驻的监听循环（后台命令完成的结果送回所属会话、定期扫描把空闲太久的子 agent 转入休眠）。给客户端用的 RPC 方法是「不在内存就先装载、取到会话、转发」的一行壳，保持外部调用稳定。

```rust
pub struct SessionManager {
    sessions: Arc<DashMap<String, Arc<Session>>>,  // 全部活跃会话（与 SessionControl 共享句柄）
    exec: ExecContext,                             // 装配源 + 全局操作的数据面（字段见上）
}
```

**会话的数据落在两张表**：session_events 是事件流——会话完整交互历史的唯一真相，对话消息（含工具调用与思考链，它们是消息的内容块）、每轮执行的边界、配置变更、压缩边界都在这里，只追加；恢复、唤醒、物化都是重放它。sessions 是给列表和检索用的索引行。

流在代码里有对应的对象：History（sessions/history.rs），一条流 = 表里键相同的全部行，键是会话 id 或子 agent 的 id。追加、重放（派生上下文）、读最后一条 Meta、分页读消息（展示）、关键词检索、删除都是它的方法——从表实例化与持久化归同一个对象。真相只在表里，对象不持有事件列表（列表可能很大、真相唯一、且要能随会话休眠销毁而不丢）；展示和检索是查询能力，走方法 + SQL 现查，不靠内存列表。SQL 细节仍在 repo 层（数据库方言），History 只表达「一段历史」的行为；装载会话时 Session 对象尚不存在，所以 History 不依赖 Session、谁都能构造。

两侧同步：产生点一个动作两步——写 session_events，再改运行期对象持有的内存上下文。落盘细节见 [03-persistence.md](03-persistence.md)。

## 执行实体：AgentRuntime

AgentRuntime 是执行实体，agent 在代码里的对应物，实现在 runtime/agent.rs。它持有循环的「这一轮」状态：取消令牌、审批等待、幂等去重。这些随每轮 start_chat_stream 部分更新：

```rust
struct AgentRuntime {
    id: String,                               // 会话内唯一身份（主 agent 恒为 "main"）
    kind: AgentKind,                          // Main | Sub（主/子同型）
    parent: Option<String>,                   // 派发者 id（Sub 用；Main 为 None）
    config: AgentConfig,                      // agent 能力：模型、工具白名单、工作目录…
    permission: Arc<Mutex<PermissionEngine>>, // 权限引擎
    context_manager: Arc<Mutex<ContextManager>>, // 内存上下文（治理者拥有治理对象，见 03）；
                                              //   user_context 也归它（环境层）
    state: AgentState,                       // 主 agent 运行状态（上面那张粗粒度机）
    pending_approval: Option<PendingApproval>,// 等待审批的工具调用（oneshot 传决定）
    cancel: CancellationToken,                // 当前轮的取消令牌——每轮 start 换新
    session_cancel: CancellationToken,        // 会话级令牌（后台维护任务挂它；destroy 取消）
    active_request_id: Option<String>,        // 幂等键：同一 request_id 的重发不重复开工
    sub_agents: Arc<DashMap<String, SubAgentEntry>>, // 名下子 agent 注册表（主 agent 用；Sub 恒空，不能再派）
    deps: RuntimeDeps,                        // 执行资源（构造时注入；run 用它起 AgentLoop）
    // + 128 条 request_id 去重队列（VecDeque），见「幂等」相关
}
```

两个刻意的「不持有」：session_id 不挂这里——归属会话由 Session 持有本对象表达，落盘键（流 id）是 AgentLoop 的字段；user_context 归 ContextManager（环境层），这里不重复持有。

**执行资源经 RuntimeDeps 注入**（registry / tools / hooks / stats / event_tx / persist_fn / control），AgentRuntime::run 用它自己起 AgentLoop——不靠外部装配。run 是关联函数（AgentRuntime 不知道自己在哪个 Arc<Mutex></mutex> 里，调用方传入）；子 agent 的「回待机收尾」经 on_done 回调注入，主 agent 无。

关键设计：取消令牌挂在 runtime 上、每轮替换。CancellationToken 一次取消即永久生效——挂在会话上的话，中断一次整条会话就废了。

**升格方向** —— 以下字段已定稿，随队列与 fork 实施落地。AgentRuntime 是「agent」的完整形态，将逐步长出：

- 待投递队列 —— 「消息入口与排队」一节的宿主，队列挂执行实体，fork 时随实体迁移
- 名下后台任务表 —— run 落定判断的一半依据
- run 落定判断 —— 队列空且名下后台任务空时转 idle、发 RunSettled。现状该事件由 AgentLoop 收尾时发，属 loop 级错位，见「loop 边界事件」一节

主/子设定：一个 session 有且只有一个主 agent，它就是常驻的 AgentRuntime；子 agent 由主 agent 派发，派出后活到把任务干完为止（干完即销毁），权限受限，典型是只读工具集、不写主历史、不能再派。子 agent 复用同一类型，差异收进 config 与权限。

**身份三件套** —— 已落地为字段，派发流程立项时接线：

```rust
pub enum AgentKind { Main, Sub }   // 树状不生图：Sub 不会再有第三态

pub struct AgentRuntime {
    pub id: String,                // 会话内唯一；主 agent 恒为 "main"，子 agent 派发时分配
    pub kind: AgentKind,           // Main | Sub——谁能收用户输入、谁能派发的判据；
                                    // 树状约束（子不能再派）的执法依据
    pub parent: Option<String>,    // Sub 记派发者；Main 为 None。结果交回与树状管理靠它
    ...
}
```

构造约定：AgentRuntime::new 写死 main / Main / None，当前唯一的构造场景是主 agent；子 agent 走专门构造，派发出生与 fork 出生共用它，前者做新任务，后者继承快照上下文继续原任务，见 [04-background-execution.md](04-background-execution.md)「两种出生」。权限差异不需要新标识：受限工具集走 config.allowed_tools，不写主历史走输出端配置，既有机制就能表达，这正是主/子同型的意图。

## 上下文管理器：ContextManager

内存上下文的拥有者：每个 step 组装前，它把消息、系统提示、环境注入合成本次的上下文；超预算时压缩，每轮用 provider 真实用量校准计量。组装、压缩、计量三件事数据耦合，由它独办。设计见 [02-context-manager.md](02-context-manager.md)。

## loop 执行体：AgentLoop

一个 loop 一个实例：起 loop 时新建，跑到模型不再要工具为止，跑完即弃。它不持有跨 loop 的状态，计量、审批、队列都在 AgentRuntime 上；自己持有的全是共享引用，包括模型路由、工具、上下文管理器、权限引擎、hooks、统计、runtime，另有本轮的取消令牌与事件发送端。

## 一次模型调用的边界：StepInput 与 ModelOutput

`StepInput` 是「发给模型的东西」，每步采样前组装、消费即弃——寿命是一个 step。它只装模型调用要的：调用设置 + 上下文。组装次序是 ContextManager 先产出完整上下文（AssembledContext），再把两者一起收进 StepInput；上下文以整体出现，不拆成散件——拆了等于在这里重复一遍组装。

```rust
struct StepInput {
    // 怎么调（本步定格）
    model: String,                              // 本次使用的模型（空名已在 prepare 回退默认）
    provider: Option<Arc<dyn Provider>>,        // 路由结果；loop 内不再二次解析
                                                //   None = 模型未注册，调用时报错
    temperature: f32,                           // 采样温度
    overrides: Option<RequestOptions>,          // 会话级覆盖（思考档位；None = 端点默认）

    // 给模型什么（ContextManager 组装产物整体收进来）
    context: AssembledContext,                  // 含 system / messages / tool_defs
}
```

工具执行要的东西不在其中：`working_dir`（执行环境）与工具白名单都由 execute_tools 从 runtime 现取——它们是 agent 级配置，与「模型调用的输入」无关。

`ModelOutput` 是「模型回来的东西」，一次采样解析的最终产物，定义在 loop_runner.rs:194：

```rust
struct ModelOutput {
    text_response: String,                  // LLM 的文本回复
    thinking: String,                       // 思考链全文（工具轮必须回传，见 message.rs 头注释）
    tool_calls: Vec<PendingToolCall>,       // LLM 请求的工具调用（可能多个）
    usage: Option<TokenUsage>,              // 本次调用的 token 用量（校准 + 状态栏显示）
}
```

两个类型一进一出，把「一次模型调用」封装成了干净的边界。循环的每一圈就是：造一个 StepInput → 拿一个 ModelOutput → 决定要不要再来一圈。

## 工具调用对象：PendingToolCall

流式响应里，工具调用的参数跨多个 delta 拼接，所以需要一个「半成品」累积到拼接完成。它就是 loop_runner.rs:87 附近的 PendingToolCall：

```rust
pub(crate) struct PendingToolCall {
    id: String,          // tool_use_id：工具结果与调用配对的钥匙
    name: String,        // 工具名称
    args_json: String,   // 参数 JSON 字符串（跨多个 delta 片段拼接）
}
```

为什么需要它单独成类型，见「工具批次执行」节的深坑——deepseek 并行流下工具调用交错到达，靠它按 id 分槽，才不会把参数张冠李戴。

## 两个状态枚举：Phase 与 AgentState

先澄清控制流：循环不是状态机驱动的，下一步做什么由代码顺序和分支决定，见「先看全景」一节的 loop 结构。两个枚举是状态的可观测面，不参与驱动：Phase 标记循环内部的细粒度阶段并广播给客户端，AgentState 标记主 agent 的粗粒度运行状态，后者控制谁可以开工。两者定义在协议层 event.rs：

```rust
/// 主 agent 的运行状态（AgentRuntime 持有，控制谁可以开工）
enum AgentState { Idle, Running, WaitingApproval, Hibernated, Completed, Error }

/// AgentLoop 内部阶段，经 PhaseChanged 事件广播给客户端
enum Phase { Initializing, PreparingStep, StreamingModel,
             ExecutingTools, Completed, Cancelled, Failed }
```

Phase 的推进带守卫，转换受一张有向图约束，实现是 loop_runner.rs 的 can_transition。比如从 ExecutingTools 只能回到 PreparingStep 再来一圈，或者进终态，不能直接跳 Completed。守卫的作用是拦截非法跳转，防止流程被绕过，转换时机仍由循环代码顺序决定。这张图是循环合法路径的静态描述：

```rust
// 允许的转换（节选，真实）
(PreparingStep, StreamingModel) | (PreparingStep, Completed)
| (StreamingModel, ExecutingTools) | (StreamingModel, Completed)
| (ExecutingTools, PreparingStep)   // 工具执行完 → 回 PreparingStep 再来一圈
| (ExecutingTools, Cancelled) | (ExecutingTools, Failed)
```

设计取舍：直接用协议层的 Phase，不设独立的内核枚举，避免重复类型和样板转换。这是源码注释的原话。

## 依赖设施

agent 不拥有、但跑起来必需的 daemon 级设施，构造时注入，热重载共享替换：

- **ModelRegistry** —— 模型路由：模型名解析到端点 provider，带默认模型与窗口声明
- **ToolRegistry** —— 工具注册表：按白名单过滤，生成工具定义，执行时按名查找
- **PermissionEngine** —— 权限引擎：deny/ask 规则 + 危险路径保护，bypass 模式仍拦 deny
- **HookEngine** —— 生命周期钩子：PreToolUse / PostToolUse
- **AgentStats** —— 全局统计：跨会话累计步数、token、工具调用

## 取消：令牌跟随轮次

场景：模型正在跑一个 5 分钟的 shell 命令，你按 Ctrl+C。

链路：TUI 发 abort RPC → SessionManager 的 abort_session（转发壳）→ Session::abort → runtime.cancel.cancel() → loop 在三个检查点感知（每个 loop 开始、流式 select、工具执行 select）→ 中断收尾。

关键设计：**取消令牌挂在 runtime 上，每轮 start_chat_stream 换新的**。CancellationToken 是一次性信号，cancel 之后永久生效——挂在会话上的话，第一次 Ctrl+C 之后后续所有对话一起步就检查到「已取消」直接退出，中断一次会话就废了。所以取「这一轮」的语义：abort 中止当前轮，下一轮换新令牌，会话继续用。

中断时还有一个补偿：如果 assistant 消息已经带着 ToolUse 落了盘（模型发起了调用但工具还没执行），loop 补一条「已取消」的 ToolResult。否则历史里留下孤儿 ToolUse，下次组装上下文时 Anthropic 端点直接 400（Anthropic 要求每个 tool_use 都有对应的 tool_result）。

## 工具批次执行

场景：模型一次返回三个调用——读文件 A、读文件 B、跑一条 grep。

**截断防御（先于一切）。** 每个调用的 args 先试 parse：解析失败的不执行，直接产出一条错误 ToolResult（「参数无效，疑似输出被截断」）。场景：模型输出被 token 上限截断，参数是半截 JSON——执行它结果不可预期，判错回传让模型重发更干净。这个检查覆盖全部协议，因为半截 JSON 必然 parse 失败，不用去跟踪各家 finish_reason 的差异。判错的调用也产出 ToolResult，配对不破。

**权限检查。** 每个调用过 PermissionEngine：bypass 模式下 deny 规则和危险路径仍然拦截。Ask 决定广播 PermissionRequired 事件给客户端，loop 挂起等审批（oneshot channel）；用户的选择经 apply_approval 落规则。

**并发执行。** 只读工具并行（buffer_unordered，上限 8——同批次读 5 个文件不该串行等 5 倍时间），写工具串行。执行返回完成序。

**同序回正。** Anthropic 协议要求 tool_result 与 tool_use 同序。并发返回的是完成序，reorder_tool_results 按原始调用序排回来。这不是理论风险——deepseek 的 anthropic 端点实测严格校验顺序，乱序直接 400。

**落库。** persist_tool_results 把整批结果合并成一条 user 消息（与 assistant 的 ToolUse 一一对应相邻——Anthropic 要求全部 tool_result 在紧跟的下一条 user 消息里，不能拆多条），经 persist 回调写进事件流，同时每个结果发 ToolCallEnd 事件。结果摘要上限 16KB：diff 类要完整（UI 看不全改动就没意义），超大结果（整文件读取）截断——那是给模型看的，UI 只要摘要。

## loop 边界事件

工具批次完成处发 LoopEnd；整个运行真正结束发 RunSettled。为什么是两个事件：RunSettled 之前 loop 可能自己再转起来（自动压缩触发、排队消息续跑），LoopEnd 给 hook 系统提供每个 loop 的边界信号。UI 只消费 RunSettled 恢复输入态。语义对齐 Pi 的 agent_end / agent_settled（调研见 pi-agent.md 第 2 节）。

已知错位（记录在案）：RunSettled 现在由 AgentLoop 收尾时发（loop_runner.rs），实际是 loop 级信号；按术语定稿它应是进程级的——AgentRuntime 判断「输入队列空 + 名下后台任务空」才落定。队列实施时把它挪到真边界。

## 后台任务

场景：模型跑 cargo test，预计 10 分钟，它选了 run_in_background。

shell_exec 立即返回任务 id，模型继续干别的。BackgroundTaskManager（exec/background.rs）托管进程：输出写临时文件，完成时经通知通道触发 SessionManager 的 watch_background_tasks 常驻循环——广播 SystemNotice（UI 提示条「任务 xxx 完成」）加 Session::inject_and_start 起新 loop 让模型消化结果。

一个细节：通知只在 loop 成功启动时广播一次。会话忙时通知回队每 500ms 重试，如果广播不幂等就会刷屏。

后台 bash 与 fork 出去的 run（Sub agent）不是一个东西——前者哑进程、后者智能执行体——但托管、通知、回流机制两者共用。

## 消息入口与排队

消息进系统的路只有一条：**会话校验并路由，执行体的 `deliver` 收下**。不管它来自谁——用户、子 agent 交回、系统通知。

```
RPC / 内部产生方
   │
   ▼
Session：校验（会话在不在、附件能不能物化）+ 路由（这条给哪个 agent）
   │
   ▼
AgentRuntime::deliver(message, timing)     ← 唯一入口
   │
   ├─ 空闲 → 投递（进窗口 + 落流）并起一轮
   └─ 忙   → 入队，等 step 边界
```

```rust
impl AgentRuntime {
    /// 唯一入口：收下一条待投递的消息。进来先入队，然后看自身状态——
    /// 空闲就立刻投递并起一轮；忙就挂着，等 step 边界。
    pub async fn deliver(&self, message: Message, timing: DeliveryTiming) -> Result<(), String>;
}
```

这条链押着三件事：

**一、判忙闲从入口移进执行体。** 会话不需要探执行体跑到哪一步；「空闲还是忙」是执行体内部的一条规则，不再是入口处的分叉。现在 `start_chat` 与 `inject_and_start` 各自判断的格局随之合并。

**二、来源不影响路径。** 用户说的、子 agent 报的、系统通知的，都从 `deliver` 进。来源之间的差别只剩两处——投递档位（能否并入当前轮）和要不要唤醒，它们随消息自己走。

**三、没有直插。** 任何要进窗口的东西都必须过队列、等边界。

**会话那层留两件事**：校验（会话活着、附件能物化）和路由（用户默认主 agent，子 agent 交回给上级）。两件都只需要成员表，不看执行体内部。

消息进执行体之后怎么排队、两档投递时机的区别、记账与崩溃恢复，见 [08-pending-messages.md](08-pending-messages.md)。

## fork：忙时让位

主 agent 正在跑一个十分钟的任务，用户说话了。上一节的队列保证消息不丢，但有一类说话等不起：用户想问个无关的问题、想发起另一件事。产品要求是「说话必应答」——长任务不能堵住对话。

解法是把对话与执行拆开：对话只有一条（session 事件流），执行可以有多个。主 agent 调 `fork_current` 工具让位——它手头的执行封装成一个 Sub agent 转到后台继续，前台空出来应答新输入。用户看到的仍是同一条流、同一个应答者；前后台调度是实现细节，不暴露成「多个聊天对象」。

三个相邻动作的分界：

| 动作           | 语义               | 什么时候用                           |
| -------------- | ------------------ | ------------------------------------ |
| 排队（上一节） | 消息等待，执行不动 | 消息是给正在跑的任务的（补充、纠正） |
| fork           | 执行让位，任务继续 | 消息等不起，需要立刻应答             |
| abort          | 执行取消，任务消失 | 用户明说「停下」                     |

**队列迁移**：队列挂在执行实体（AgentRuntime）上，fork 时按档位分家——「并入当前轮」的条目随 Sub 走（即时纠正是给那份执行的），「等本轮结束」的留在前台主 agent（等的是下一个 run）。

子 agent 与后台命令的执行模型：两种出生（派发 / fork）、六个工具、双向通信、通知回流、持久化。

## 模块边界（谁管什么）

代码级模块职责：

| 模块                     | 职责边界                                                                                                                                      |
| ------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------- |
| loop_runner              | 循环本体：loop 编排、事件广播、取消响应、失败保护                                                                                             |
| tool_executor            | execute_tools：权限检查、并发执行、重排                                                                                                       |
| Session / SessionManager | Session 起 loop 编排；Manager 集合与装配（RPC 面转发壳在 Manager）                                                                            |
| session/manager          | 事件落库（persist 回调）、runtime 状态（令牌、配置）                                                                                          |
| context/*                | 一切组装相关：prompt（文案模板）、历史视图、压缩、计量。loop 只调 assemble 拿 StepInput                                                       |
| provider/*               | 模型域：协议适配 + registry（模型路由，原 model_registry.rs）+ retry（流式重试）；tools/mcp 为外部工具来源（原 agent/mcp.rs）——三处同批归域 |

### 对象结构

术语定稿（agent = 执行实体/进程，run = 状态，见 01 §1 六词）对应的对象收拢——每个对象一句话职责，不重叠：

| 对象                               | 是什么                           | 管什么                                                                            | 明确不管                    |
| ---------------------------------- | -------------------------------- | --------------------------------------------------------------------------------- | --------------------------- |
| **DaemonState**              | daemon 进程共享态                | SessionManager 引用 + audio 配置                                                  | 不碰业务逻辑                |
| **Session**                  | 会话（自足）                     | 起 run 编排 + 子 agent 池 + 审批/查询/压缩 + 后台回流注入（ExecContext 注入资源） | 不做 loop 内部步骤          |
| **SessionManager**           | 薄中枢                           | 会话集合与生命周期 + 装配（ExecContext）+ 全局操作（reload/models/stats）+ 全局泵 | 不做会话内部编排            |
| **Session + ContextManager** | 数据侧                           | 历史事件流、上下文组装、事件流                                                    | 不管执行                    |
| **AgentRuntime**             | 执行实体（「agent」，主/子同型） | 身份、待投递队列、名下后台任务、取消令牌、运转状态（run）与落定判断   | 不持有历史（用 session 的） |
| **AgentLoop**                | loop 执行体                      | 一段模型连续决策，spawn 后自灭                                                    | 无身份、无跨步状态          |

主/子设定：一个 session 有且只有一个主 agent（AgentRuntime 常驻、唯一接收用户输入、全量工具、输出落 session 历史）；子 agent 由主 agent 派发，派出后活到干完为止、受限工具集（典型只读）、结果只回主 agent、不能再派（树状不生图）。身份三件套（id / kind / parent）已落地为字段，见「执行实体：AgentRuntime」节——派发流程立项时接线。

## 记录在案的几处收敛

**会话域已定稿**（原 hub 退役后经两轮收敛）：Session 自足——起 run 编排（exec.rs）、子 agent 池、审批/查询/压缩都归它；SessionManager 是薄中枢——集合与生命周期、装配、全局操作、全局泵；两者之间的桥是 ExecContext（装配时注入的外部资源，热重载经共享句柄生效）。工具回调面（AgentControl）由 SessionControl 实现：按 session_id 路由到会话，具体池操作在 Session。域文件组织见 sessions/ 模块头注释。

**runtime 一词两用与状态命名（已完成）**：daemon 层状态类型更名 DaemonState，其字段先后经 runtime → hub → session_manager（原名与 core 层 AgentRuntime 同词不同物）；core 层 SessionState 更名 AgentState（它描述的是主 agent 运行态，原名名不副实）。

**一个长期方向（记录在案）**：loop_runner 现在 700+ 行一层，Pi 的切法是裸循环（agent-loop.ts，无状态）和会话编排（harness/，状态与持久化）分两层。下次大动 loop 时照这个方向拆。

---

**上一篇** [03-session/01-session-model.md](../03-session/01-session-model.md)——一次对话怎么存、怎么活。**下一篇** [02-context-manager.md](02-context-manager.md)——每次请求发给模型的那一大包东西是怎么组装、怎么压缩、怎么计量的。
