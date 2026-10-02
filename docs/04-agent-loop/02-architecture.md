# 04 · 架构概览：一轮对话是怎么跑起来的

> 状态：实施蓝图（2026-10-02）。核心循环与执行实体已实施；队列 / fork 相关按「升格方向」一节立项实施。
> 读完这篇你能回答：**你在界面上敲一条消息回车之后，内核里依次发生了什么？一轮对话要用到哪些对象、各自管哪一段？取消、工具并发、排队、让位这几种情况分别怎么处理？**
> 术语沿用 [01-reference-loops.md](01-reference-loops.md) §1 定下来的六个词（agent 是执行实体、run 是状态、loop 是一段连续决策、step 是一次行动）。上一篇是三家参照设计，这一篇是我们自己的回答，下一篇 [03-context-manager.md](03-context-manager.md) 钻进上下文那一块。

## 先看全景：一轮对话从头到尾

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

**第 1 步：进入循环。** Session 的 start_chat 做三件事：检查会话状态（Running 即拒绝；服务端队列落地后此处只剩幂等重试与销毁检查，见「排队与输入投递」节）、换一个新的取消令牌、经 AgentRuntime::run 起 AgentLoop。每次消息一个新实例，不跨消息复用。（RPC 面的 start_chat_stream 是 SessionManager 的转发壳：load + get + 转发。）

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
  - **输入队列与后台任务表** —— 尚未落地，随队列与 fork 一节实施。steer / followUp 两条输入队列，加上名下后台任务 Sub agent 与 bash 的登记表。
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

两侧同步：产生点一个动作两步——写 session_events，再改运行期对象持有的内存上下文。落盘细节见 [04-persistence.md](04-persistence.md)。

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

关键设计：取消令牌挂在 runtime 上、每轮替换。CancellationToken 一次取消即永久生效，曾经挂在会话上，导致中断一次会话就废，见「取消」一节的历史。

**升格方向** —— 以下字段已定稿，随队列与 fork 实施落地。AgentRuntime 是「agent」的完整形态，将逐步长出：

- steer / followUp 两条输入队列 —— 「排队与输入投递」一节的宿主，队列挂执行实体，fork 时随实体迁移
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

构造约定：AgentRuntime::new 写死 main / Main / None，当前唯一的构造场景是主 agent；子 agent 走专门构造，派发出生与 fork 出生共用它，前者做新任务，后者继承快照上下文继续原任务，见 [05-background-execution.md](05-background-execution.md)「两种出生」。权限差异不需要新标识：受限工具集走 config.allowed_tools，不写主历史走输出端配置，既有机制就能表达，这正是主/子同型的意图。

## 上下文管理器：ContextManager

内存上下文的拥有者：每个 step 组装前，它把消息、系统提示、环境注入合成本次的上下文；超预算时压缩，每轮用 provider 真实用量校准计量。组装、压缩、计量三件事数据耦合，由它独办。设计见 [03-context-manager.md](03-context-manager.md)。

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

关键设计：**取消令牌挂在 runtime 上，每轮 start_chat_stream 换新的**。CancellationToken 是一次性信号，cancel 之后永久生效。曾经令牌挂在会话上、从不更换——第一次 Ctrl+C 之后，后续所有对话一起步就检查到「已取消」直接退出，中断一次会话就废了。修复：换成「这一轮」的语义，abort 中止当前轮，下一轮新令牌，会话继续用。

中断时还有一个补偿：如果 assistant 消息已经带着 ToolUse 落了盘（模型发起了调用但工具还没执行），loop 补一条「已取消」的 ToolResult。否则历史里留下孤儿 ToolUse，下次组装上下文时 Anthropic 端点直接 400（tool_use 和 tool_result 必须配对，完整约束见 [../01-protocol.md](../02-protocol/01-protocol.md)）。

## 工具批次执行

场景：模型一次返回三个调用——读文件 A、读文件 B、跑一条 grep。

**截断防御（先于一切）。** 每个调用的 args 先试 parse：解析失败的不执行，直接产出一条错误 ToolResult（「参数无效，疑似输出被截断」）。场景：模型输出被 token 上限截断，参数是半截 JSON——执行它结果不可预期，判错回传让模型重发更干净。这个检查覆盖全部协议，因为半截 JSON 必然 parse 失败，不用去跟踪各家 finish_reason 的差异。判错的调用也产出 ToolResult，配对不破。

**权限检查。** 每个调用过 PermissionEngine（细节见 [../05-tools-and-permissions.md](../05-agent-tools/05-tools-and-permissions.md)）：bypass 模式下 deny 规则和危险路径仍然拦截。Ask 决定广播 PermissionRequired 事件给客户端，loop 挂起等审批（oneshot channel）；用户的选择经 apply_approval 落规则。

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

## 排队与输入投递（设计定稿，待实施）

队列解决「消息不丢」，fork（下节）解决「应答不阻塞」——队列是默认路径，fork 是疏通出口，决定器选择走哪条。

### 参照系：忙时输入，四家怎么处理

- **Codex**：steer input 排队，下一次采样请求前合并进上下文。轻到几乎没有机制——还区分「送达≠开工」：send_message 只投递不触发新轮次，followup_task 才触发。
- **Claude Code**：没有 mid-loop steer——query 循环内无输入入口，loop 进行中到达的新输入由 QueryEngine 排队、本轮结束重放，interrupt() 负责中断（query.ts:875-878、:1158）。忙时输入粒度比 Codex 粗，「打断」由 interrupt 单独承担。
- **dsh**：最完备的 inbox 模型。两条有序队列（next-loop / next-step），一个原语 `send(message, target, wakeup)`，followup/steer/inject 是三个预设；claim 规则明确（step 边界取全部 next-step，loop 边界加取一条 next-loop）；**pending 的每次变更都是 durable 事件**，重放可还原；`cancel(cause, {keepInbox})` 区分「取消执行」与「丢弃队列」。
- **Pi**：两层 while——内层 loop 开始前问一次「有没有 steer」，外层判终止时问一次「有没有 followUp」。关键洞察：这两个「问」是注入的回调（getSteeringMessages / getFollowUpMessages），**loop 只约定排空时机，不管队列在哪**——会话层、扩展、远程客户端都能塞，loop 一行不改。

共识清晰：**不拒绝、入队、在边界合并**。分歧只在队列放哪（loop 回调 / 集中 inbox / 客户端）和 durable 程度。

### 实施状态（2026-10-02 已实施）

本节设计已落地（路线图 1.12）：协议（DeliveryMode + InputQueued/InputClaimed）、runtime 两条 FIFO、loop 的排空点、TUI 本地单槽退役、崩溃重投全部就位，行为与下文设计一致。此前的状况是：回复进行中 send 直接拒绝（SessionBusy），TUI 用客户端单槽做本地补偿——排队只发生在 TUI、且要等整个 run 结束才进服务端。现在排队归 daemon：入队落 SessionEvent 是既有写路径的延伸，重放可还原。与初稿的出入见本节末「实施注记」。

### 设计

**投递模式**。session.send 加可选参数 delivery：

- `steer`：入 next-step 队列。下一个 loop 的 prepare_step 组装前并入消息列表，模型这一轮就看到——适合「别动测试文件」这种即时纠正。
- `followUp`：入 next-loop 队列。run 的终止判定前检查：队列非空则不结算，取全部（按序）作为新输入继续跑——适合「干完顺便把文档也更新了」。
- 缺省语义：会话空闲 = 开工（现状不变）；忙时缺省 = followUp（向后兼容——TUI 现有的本地排队转正为 followUp，行为连续）。SessionBusy 从此只存在于会话已销毁的场景。◆

**队列所有权与持久化**。runtime 持两条 FIFO（next-step / next-loop）。每次入队/出队落 SessionEvent——新增 `InputQueued { delivery, message }` 与 `InputClaimed { ids }`（serde default，旧事件流不受影响）。这让我们比 Pi 的回调方案更进一步：Pi 的队列在会话层内存里，daemon 重启即丢；我们的队列重放可还原，崩溃恢复有据可依。

**排空点**（Pi 的时机语义 + dsh 的 claim 规则）：

1. **step 边界**（prepare_step 开始，组装之前）：取空 next-step 队列，消息按序并入本轮输入。正在审批挂起也照排——审批超时 Deny 后循环继续，下一个边界自然吃到。
2. **run 终止判定**（自然停止、无工具调用时）：next-loop 队列非空 → 取全部作为新输入继续，不落 LoopEnd{Completed}。RunSettled 只在两队列皆空时才发——「尘埃落定」语义不变。

**abort × 队列**。学 dsh 的 keepInbox 区分：abort 取消执行，**清空 next-step（过时的纠正没有意义）、保留 next-loop**；且中止后 followUp **不自动续跑**——用户按停止的语义优先，排着的活等下次显式 send 时按序消费。◆

**崩溃恢复**。run 中途 daemon 崩溃，resume 时 repair_unclosed_turns 合成 loop_end(interrupted)（既有机制），未消费的队列条目按序重投为普通用户消息——它们从未被处理过，重投是安全的。◆

**三端归一**。落地后 TUI 删本地单槽（SessionBusy 在正常场景不再出现）；Web 忙时发送自动变 followUp 并显示排队位次；入队广播 SystemNotice（「已排队：第 N 位」），排空不单独广播——消息会以正常的 user 消息出现在流里。

### 边界情况一览

| 情形            | 行为                                               |
| --------------- | -------------------------------------------------- |
| 忙时无 delivery | 缺省 followUp                                      |
| 审批挂起时入队  | 允许；审批结果落地后下一个边界消费                 |
| abort           | 清 steer、留 followUp、不自动续跑                  |
| 手动压缩中入队  | 压缩占位也是 Running，照常入队，压缩完成后排空     |
| 会话销毁        | 队列随会话丢弃（destroy 现有语义）                 |
| request_id 重放 | 幂等去重队列已有（runtime.rs:69-80），入队同样受检 |
| 崩溃恢复        | 未消费条目重投为普通消息                           |

### 明确不做

- **nextTurn 第三态**（下个 loop 开始时注入）：与 followUp 的差异只在时机粒度，没有真实需求前不加——投递模式每多一个，三端的 UI 和心智都要跟着长。
- **inject**（只入上下文不唤醒）：那是 hook 系统 additionalContext 的领地（见 [../05-tools-and-permissions.md](../05-agent-tools/05-tools-and-permissions.md) 的 hook 扩展设计），不走输入通道。
- **错误扣留 / 续写重试**（Claude Code 的 max_output_tokens 升级重试）：增强项，等有真实的截断高频场景再立项。截断的基本防御已有——半截 JSON 必然过不了 args 解析（见「工具批次执行」的截断防御）。

### 实施注记（与初稿的出入，2026-10-02）

- **InputQueued 带 id**：初稿是 `{ delivery, message }`，实施加了条目 id——InputClaimed 按 id 对账、崩溃恢复靠「已 queued 未 claimed」重投，没有 id 这两件事都做不了。
- **入口排空（新增的第三个排空点）**：「abort 保留的 followUp 等下次显式 send 时按序消费」需要一个落地点——空闲 start_chat 把残留迁入 steer 队列头部（保持原序），run 入口（user_msg 处理之前）先排空一次，让「排队的在前、新说的在后」的时序成立；step 边界排空只管运行中新入队的。
- **TUI 单槽退役方式**：忙时发送直接走 start_chat（服务端入队），本地不再存消息；「已排队：第 N 位」由服务端 SystemNotice 回来。发送路径保留现有事件订阅（换成新订阅会丢掉替换瞬间还在管道里的事件）。
- **Web 排队提示未做**：Web 端不带 delivery 天然吃缺省 followUp（不再收 SessionBusy）；「排队位次」的界面提示归 Web 端后续批次。
- **测试落点**：repo 级对账（queued → claimed 清账）、session 级（忙时入队/abort 清理/claim 按序）已有单测；run 级端到端归路线图 3.8。
- **测试断言清单**：入队/排空/abort 清理/崩溃重投四条事件流断言（golden 回放场景的天然候选，见测评篇）。

## fork：忙时让位

主 agent 正在跑一个十分钟的任务，用户说话了。上一节的队列保证消息不丢，但有一类说话等不起：用户想问个无关的问题、想发起另一件事。产品要求是「说话必应答」——长任务不能堵住对话。

解法是把对话与执行拆开：对话只有一条（session 事件流），执行可以有多个。主 agent 调 `fork_current` 工具让位——它手头的执行封装成一个 Sub agent 转到后台继续，前台空出来应答新输入。用户看到的仍是同一条流、同一个应答者；前后台调度是实现细节，不暴露成「多个聊天对象」。

三个相邻动作的分界：

| 动作           | 语义               | 什么时候用                           |
| -------------- | ------------------ | ------------------------------------ |
| 排队（上一节） | 消息等待，执行不动 | 消息是给正在跑的任务的（补充、纠正） |
| fork           | 执行让位，任务继续 | 消息等不起，需要立刻应答             |
| abort          | 执行取消，任务消失 | 用户明说「停下」                     |

**队列迁移**：队列挂在执行实体（AgentRuntime）上，fork 时按去向分家——steer 队列随 Sub 走（排队的即时纠正是给那份执行的），followUp 留在前台主 agent（等的是下一个 run）。

执行模型全在 [05-background-execution.md](05-background-execution.md)：两种出生（派发 / fork）、六个工具、双向通信、通知回流、持久化。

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
| **AgentRuntime**             | 执行实体（「agent」，主/子同型） | 身份、队列（steer/followUp）、名下后台任务、取消令牌、运转状态（run）与落定判断   | 不持有历史（用 session 的） |
| **AgentLoop**                | loop 执行体                      | 一段模型连续决策，spawn 后自灭                                                    | 无身份、无跨步状态          |

主/子设定：一个 session 有且只有一个主 agent（AgentRuntime 常驻、唯一接收用户输入、全量工具、输出落 session 历史）；子 agent 由主 agent 派发，派出后活到干完为止、受限工具集（典型只读）、结果只回主 agent、不能再派（树状不生图）。身份三件套（id / kind / parent）已落地为字段，见「执行实体：AgentRuntime」节——派发流程立项时接线。

## 记录在案的几处收敛

**会话域已定稿**（原 hub 退役后经两轮收敛）：Session 自足——起 run 编排（exec.rs）、子 agent 池、审批/查询/压缩都归它；SessionManager 是薄中枢——集合与生命周期、装配、全局操作、全局泵；两者之间的桥是 ExecContext（装配时注入的外部资源，热重载经共享句柄生效）。工具回调面（AgentControl）由 SessionControl 实现：按 session_id 路由到会话，具体池操作在 Session。域文件组织见 sessions/ 模块头注释。

**runtime 一词两用与状态命名（已完成）**：daemon 层状态类型更名 DaemonState，其字段先后经 runtime → hub → session_manager（原名与 core 层 AgentRuntime 同词不同物）；core 层 SessionState 更名 AgentState（它描述的是主 agent 运行态，原名名不副实）。

**一个长期方向（记录在案）**：loop_runner 现在 700+ 行一层，Pi 的切法是裸循环（agent-loop.ts，无状态）和会话编排（harness/，状态与持久化）分两层。下次大动 loop 时照这个方向拆。

---

**上一篇** [01-reference-loops.md](01-reference-loops.md)——Codex / Claude Code / dsh 三家的循环是怎么写的。**下一篇** [03-context-manager.md](03-context-manager.md)——每次请求发给模型的那一大包东西是怎么组装、怎么压缩、怎么计量的。
