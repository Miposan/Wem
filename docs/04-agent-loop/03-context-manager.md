# ContextManager 设计（上下文管理器）

> 状态：定稿。
> 读完这篇你能回答：**模型每一圈看见的内容是谁拼出来的？放不下了怎么压？它占了多少窗口又是怎么算出来的？**
> 承接 Session 模型（[../02-session-model.md](../03-session/01-session-model.md)）的组装层。实现与文档冲突时，要么改实现要么改文档并注明原因。

## 定位与职责：四合一

先看场景。一轮对话正在跑，模型每转一圈都要发一次请求，而这一次请求里得有：它是谁、有哪些工具可用、这份代码库现在是什么状态（git 分支、工作目录）、之前聊过的内容。这些内容每转一圈都得重新准备一次——从哪儿来、拼成什么样、超没超预算，就是这一篇要讲的全部。

**ContextManager 是为 agent 服务的特殊实体：每次 agent 行动（loop）前的上下文，由它全权处理。**

它同时是**内存上下文的拥有者**——治理者拥有治理对象。这条归属是后来改出来的：此前消息视图挂在 Session 上，管理器组装的时候 clone 一份来用，于是折叠、截断、分账的结果下一步就丢了；现在 context 字段（`Vec<ViewedMessage>`，带来源）是管理器自己的状态，折叠 / 截断 / 分账的结果持续有效。

四件事合在一个实体里，因为数据把它们绑死了：压缩要用到计量；压缩会改写组装的输出；统计计量又是在组装产物上做的。拆开就得分头维护同一份数据。

| 职责 | 吸收自 | 说明 |
|---|---|---|
| 组装 | prompt.rs 组装段 + loop 的 prepare_turn | 来源分层管线 + 预算仲裁 |
| 验证 | （新增）组装出口产物质检 | tool_use↔tool_result 配对、超长 tool_result 截断修正；未来 hook/记忆注入后的结构校验也归这里 |
| 压缩 | compressor.rs 整体 | LLM 摘要 + boundary 追加（自身的预算手段） |
| 计量 | loop 的 `current_context_used` + Usage 事件 | 估算 + provider 真实 usage 校准，快照单一来源 |

**实例粒度：per-agent**——主 agent 和每个子 agent 各有各的预算与压缩状态；子 agent 派发时随 AgentRuntime 一起构造。

不持久化——状态从事件流派生（boundary 在流里，用量可以从 usage 事件重算）。

实施注记（更新）：由 **AgentRuntime 持有**（`Arc<Mutex<ContextManager>>` 字段）——锁分离不受影响：ContextManager 有自己的锁，assemble 里含 provider 长 await 时，审批、去重这些运行时操作走 runtime 锁，两边互不阻塞。此前由会话条目持有，随所有权归位迁入 AgentRuntime。

## 参照系：四家的压缩与计量

这块设计不是凭空来的。要回答三个问题：什么时候该压、压出来的摘要长什么样、用量怎么算。三家参考实现都给过答案，我们对齐过一遍。

**压缩时机，防线往后备得越深越安全。** Codex 布了三道防线：发请求前本地估算、响应里读服务端实测用量、真撞上 ContextWindowExceeded 报错时兜底——兜底的关键动作是把本地估算账直接填满到窗口上限，否则同一条超限请求会被反复重试。Claude Code 在每次循环迭代的入口跑多级压缩流水线，真撞上 prompt too long 错误还有两阶段恢复。dsh 把压缩压力放在 agent/pre-step 瀑布（请求推导前施压），超限错误走 agent/request-error 瀑布统一处理。我们的现状是第一道：行动前组装时预判（估算超阈值先压再组装）。v2（定稿）把这一道异步化：soft 线后台预备、hard 线同步兜底——比 Codex 的防线更前移，压缩与执行重叠进行。已规划的增强：报错兜底 + 记账填满。

**摘要质量，结构化程度决定恢复能力。** Pi 的 checkpoint prompt 是固定六段（Goal / Constraints / Progress / Key Decisions / Next Steps / Critical Context），明确写给「下一个接手的 LLM」看——本设计的 checkpoint 提示词即源于此，已落地。Pi 还有两条我们没做的：二次压缩不从头再摘，而是按 UPDATE_INSTRUCTIONS 把新进展并进原有结构；每次压缩记录本次涉及的 readFiles / modifiedFiles，多轮压缩间累计继承，文件操作史不丢。这两条是压缩质量的下一个台阶。

**计量，双轨是共识。** Codex 的「估算 → 实测 → 报错」三档其实就是双轨加兜底；Claude Code 每次成功调用即累加、按 input/output/cache 等类别分计、可跨 resume 接续；dsh 的 token-meter 是「实测锚点 + 启发式增量」——游标记录消耗到第几条事件，最近一次真实 usage 作锚点，锚点之后的新增内容用启发式估。本设计的 calibrate（provider 真实 usage 对账）+ reestimate（全量字符重估）+ snapshot 取二者较大值，正是同一思路；差异在分账粒度（我们还没有 cache 类拆分）与持久化（Claude 和 dsh 的计量可跨重启，我们的 UsageState 在内存里）。

## 输入治理：来源标记 + 注入区（已实施）

模型看见的每一段内容，总得有人答得出「它是从哪来的」。这一节讲两个配套机制：**来源标记**给每条输入提供归因；**组装关口**是所有输入的必经之路——任何输入要影响 step 上下文，只有管理器的组装这一条路，没有第二条小道。

### 所有权分界（数据流纪律）

一句话：**事实写一次（Session 事件流），上下文现组装（ContextManager），step 只见成品（StepInput）**。

| 状态 | 所有者 | 说明 |
|---|---|---|
| 事件流（DB） | Session 域 | 唯一持久化，全量事实，永不改写（append_session_event 唯一写路径） |
| 内存上下文（消息列表带来源 + 注入区 + 计量 + 压缩状态） | **ContextManager** | 治理者拥有治理对象；per-agent；重放重建喂回 |
| StepInput | 无主 | 每步组装的成品，消费即弃 |

同步纪律：产生点一个动作两步——persist 落事件流 + append_message 进管理器内存上下文。

恢复：derive_messages 重放（应用折叠规则）→ 经 AgentRuntime 构造喂给管理器（initial_context 参数）。Session 句柄已退役——运行期只需要 session_id 字符串（AgentRuntime 持有），消息投影在 ContextManager，持久化在 SessionManager；运行期条目是 Session 对象（持 runtime + 配置快照 + 事件通道）。

### 来源标记（MessageSource）

它回答的是「内容从哪来」，不回答「怎么投递」——排队 steer/followUp 投递后并入的消息，来源都是 User，投递方式是队列事件的维度：

| 值 | 含义 | 仲裁语义 |
|---|---|---|
| User | 用户输入（含队列投递并入的） | 永不截断 |
| ToolResult | 工具执行结果（含子 agent 交回，将来同形态） | 可截断、可再压缩 |
| Environment | 环境更新注入（不落流，仅组装视图内使用） | 可丢（旧值过期无害） |
| Hook | hook 注入的上下文（不落流） | 按注入方声明 |
| Compact | 压缩摘要（派生 boundary 头部；管理器生成） | 最底（再压缩的原料） |

落点：SessionEvent::Message 事件变体带 source（事件流标注，serde default None 兼容旧流；None = assistant，模型产出非输入）。ViewedMessage（message + source）是管理器内存上下文的元素——组装、仲裁、截断、分账全程带来源操作，出口投影剥掉，`Vec<Message>` 给模型（Message 类型零改动，三协议投影零改动）。

旧流归位（不兼容、按语义）：无 source 的事件派生时内容含 tool_result 块 → ToolResult；actor=system 的旧环境消息跳过（环境现现场重采）；其余 → User。

### 事件流 vs 注入：信息进上下文的两条路

**事件流只记事实，状态走注入区**：

| 来源 | 受理时机 | 落流？ | 管理方式 |
|---|---|---|---|
| 用户消息 | send 时 | 落流 | persist + append → 事件流（发生过的事实，重放可还原） |
| 工具结果 | 执行完成即刻 | 落流 | persist + append → 事件流（配对不变量 + 重放需要） |
| 环境更新 | 组装时现场采集 | **不落流** | 注入区：diff 出变化 → 合入本次发送视图 |
| hook 上下文 | 组装时领取 | **不落流** | 注入区：每次组装现取现用 |

环境为什么不进事件流：此前环境更新是落流的，于是永久占着历史预算、只能靠仲裁丢弃；现在环境是当前状态、不是历史事实，旧值不再占事件流，重放会话时现场重采——语义本就更对。

### 计量分账

reestimate 按来源分桶累计，UsageSnapshot.by_source（降序）→ Usage 事件 → TUI /status 的 breakdown 行（「上下文被什么吃掉了」）。这是预算仲裁按来源策略化的数据地基：先看见，再谈怎么砍。append_tool_result 补丁已删（分账从带来源的组装视图全量算出）。

### 接口形态：struct 加 ContextPolicy

**接口形态：struct + ContextPolicy**（不用 trait）。理由：策略差异目前是参数级（threshold / keep_tail / 分层开关），不是行为级；struct → trait 单向便宜，反向昂贵。

**抽 trait 的触发条件**（写死，防摇摆）：组装流程出现结构性分叉且 policy 开关表达不了（如第三方组装策略插件化）时再抽。

## 接口

（随所有权归位更新为实施后形态）

```rust
/// 上下文管理器（组装 + 压缩 + 计量 + 内存上下文拥有者；per-agent 实例）
pub struct ContextManager {
    policy: ContextPolicy,
    max_context_tokens: u32,
    usage_state: UsageState,       // 估算值 + provider 校准值 + 按来源分账
    compact_state: CompactState,   // 后台压缩的状态：in_flight / pending / no_progress
    context: Vec<ViewedMessage>,   // 内存上下文（治理对象；带来源）
    last_environment: Option<EnvironmentSnapshot>,  // 注入区的环境基准
}

impl ContextManager {
    /// 产生点两步之二：追加进内存上下文（落流由调用方经 persist 完成）
    fn append_message(&mut self, message: Message, source: Option<MessageSource>);
    /// 恢复时整表替换（重放产物）
    fn set_context(&mut self, context: Vec<ViewedMessage>);
    /// 压缩折叠：摘要(Compact) + 尾部(来源找回) + 差量(base_len 之后)
    fn apply_compact_to_context(&mut self, outcome: &CompactOutcome);

    /// 每 step 组装：⓪ 应用后台压缩 → ③ 预算预判（hard 线兜底）→
    /// ①② 环境注入 + 组装视图（带来源）→ 质检 → ④ 分账重估 → 投影剥来源
    pub async fn assemble(&mut self, req: AssembleRequest) -> AssembledContext;

    /// 计量校准：provider 返回真实 usage 时对账（把估算漂移纠正回来）
    pub fn calibrate(&mut self, input_tokens: u32, output_tokens: u32);

    /// 快照：TUI ctx% 与 AgentEvent::Usage 的单一来源（含压缩状态与分账）
    pub fn snapshot(&self) -> UsageSnapshot;

    /// 对外只读投影（session.get RPC 用；剥掉来源）
    pub fn context_messages(&self) -> Vec<Message>;
}

pub struct AssembleRequest {
    pub session_id: String,        // boundary 落流寻址；内存上下文在管理器自身
    pub user_context: UserContext,
    pub agent_config: AgentConfig,
    pub tools: Arc<ToolRegistry>,
    pub provider: Option<Arc<dyn Provider>>,  // None = 模型未注册：跳过压缩，其余照常组装
    pub model: String,
    pub persist: PersistFn,        // boundary 落流走事件流唯一写路径
}

/// 只装给模型的东西：计量快照按需从 snapshot() 取，
/// 压不动警告位由 take_compact_stalled() 取走
pub struct AssembledContext {
    pub system: String,            // 静态基底 + 初始环境快照
    pub messages: Vec<Message>,    // 出口投影（来源已剥；模型只见此形态）
    pub tool_defs: Vec<ToolDef>,
}
```

**重组频率：每 step 组装一次**（run() 每圈调 prepare_step）；工具结果 append 之后，下一步组装从内存上下文 + 注入区现场合成——压缩预判与环境变化因此每步都能吃到。（修正：原表述「每 loop 组装一次、loop 内只增量追加」与实现不符。）

实现注记：估算在每次 assemble 时全量重算（没有增量状态），calibrate 记录 provider 真实值作 snapshot 的下限锚点——增量计量在预算吃紧成为实际问题时再补。

## 组装管线：来源分层

一次组装按下面的顺序走，越靠前的越稳定：

```
① 基底     静态角色 + 工具说明（随白名单重建）
② 环境     初始快照进 system + 变化走 <environment-update> 消息注入（见「环境注入规则」一节）
③ 记忆     knowledge 检索附着（预留位，MVP 空实现，见「记忆层」一节）
④ 历史     room 派生视图（derive_messages + 压缩投影）
⑤ 仲裁     token 预算不够时按优先级从尾砍：
           近期对话 > 任务记忆 > 环境更新 > 远期摘要
```

## 环境注入规则：频率 × 时效

环境信息有好几种，处理办法不一样，按两个维度分类：**变化频率 × 时效敏感性**（也就是「它变了，模型是不是必须马上知道」）：

| 项 | 频率 | 时效敏感 | 策略 |
|---|---|---|---|
| git 分支 / 工作目录 | 低 | 低（过期无害） | 初始快照进 system；变化时也注入更新（便宜） |
| 权限模式 | 低（未来多模式后中频） | **高**（过期 = 模型越权行为） | 初始快照 + **变化即时注入**，下一轮生效 |
| 打开的文档 | 中 | 高（上下文相关性） | 初始快照 + 变化即时注入 |
| 时间 | 高 | — | **不注入**，模型经 current_time 工具自查 |

一句话规则：**除时间外，变化时都注入更新；频率只决定进不进初始快照。**（变更：注入不再落流——环境消息从此不进事件流，见「输入治理」节。）

反面模式（禁止回归）：把环境信息拼进用户消息文本——永久进历史、旧值烧 token、变化延迟生效（Wem 旧实现的坑，已列入退役清单）。

## 压缩与计量

### 压缩机制 v2：后台预备 + step 边界替换（已实施）

先说它要解决的问题：对话越来越长，迟早超过模型的窗口。如果等到真超了才在现场停下来压缩，用户看到的就是一个卡住不动的界面。所以压缩与执行**重叠**进行，前端无感。两级阈值：

- **soft 线**（compact_soft_threshold，默认 0.75）：后台预备压缩启动。执行完全不停——当前 loop 继续、工具继续跑、结果继续落流；压缩在旁边慢慢跑
- **hard 线**（compact_threshold，默认 0.85，现值）：同步兜底。assemble 预判发现真超限且后台无就绪结果时，就地压缩（即现状行为，罕见路径——涨太快时的保险）

机制四步：

1. **触发**（共用一个检查，内部去重——进行中/待应用槽非空则跳过）：calibrate 处（provider 真实 usage 每 step 回来，优先）+ assemble 出口（字符估算，兜冷启动首步无真实值）
2. **后台任务**：短锁从管理器内存上下文拷消息快照（clone 后立即放锁，摘要全程不持锁）→ LLM 摘要请求 → 结果（boundary_seq + 摘要 + 保留尾部）入「待应用」槽
3. **应用**（下一个 step 边界）：assemble 开头检查槽 → 有就绪结果则先 `apply_compact_to_context`（内存上下文折叠 + CompactBoundary 落流）→ 再组装，零等待。应用点必须在 step 边界是**正确性约束**：tool_use↔tool_result 配对完整才能落 boundary，step 开始处（工具结果全落库后）天然是安全边界
4. **覆盖差量**：压缩基于启动时的快照，期间新增消息（seq N+1、N+2…）在应用时原样接在摘要+尾部之后——append-only 事件流天然支持，boundary 只是视图折叠点，不丢信息

**压缩期间历史还在长**——这正是「无感」的实现方式：不阻止执行追加，折叠时把新增部分保留在尾部。

六项拍板（逐题确认）：

| 事项 | 决定 |
|---|---|
| 摘要模型 | 可配置 compact_model，缺省会话当前模型；摘要请求用低温 |
| 轮级 abort | 后台压缩**跑完**——压缩是维护任务不属执行，不挂轮级取消令牌 |
| 会话销毁 | **取消**——挂会话级令牌，destroy 时 cancel |
| 压不动 | 允许再触发，连续 2 次（可配）应用后仍超 soft → 警告提示换大窗口模型 |
| 触发信号 | calibrate + assemble 出口共用检查，真实值优先、估算兜冷启动 |
| 可见性 | 状态栏轻量标记（协议带压缩状态字段）；boundary 落流可重放，进行中状态走实时事件 |

### 不变的部分

- **动作**：追加 `compact_boundary` 事件（含摘要 Message），**历史永不改写**（Session 模型 [../03-session/01-session-model.md](../03-session/01-session-model.md)）
- **配对不变量**：boundary 只落在 tool_use↔tool_result 配对完整边界（压缩侧的边界保证，亦是 v2 应用点选 step 边界的原因）；组装出口的配对保证（移除孤儿 tool_use）在 validate 模块——两道关各管一段
- **计量**：字符估算（现状算法）+ provider 真实 usage 每轮对账校准；snapshot 是 context% 显示的唯一真数
- **生命周期归属**：后台压缩可跨 run 存活（完成时 run 已落定则结果等下一个 run 的第一个 step 应用）；将来增强——idle 时主动压缩，槽机制是现成地基

## ContextPolicy：三级配置

```rust
pub struct ContextPolicy {
    /// hard 线：同步兜底压缩阈值（占窗口比例，默认 0.85）
    pub compact_threshold: f32,
    /// soft 线：后台预备压缩启动阈值（默认 0.75；v2）
    pub compact_soft_threshold: f32,
    /// 摘要专用模型（缺省 None = 会话当前模型；v2）
    pub compact_model: Option<String>,
    /// 压缩保留尾部消息数（默认 4）
    pub compact_keep_tail: usize,
    /// 压不动上限：连续 N 次应用后仍超 soft 线则警告（默认 2；v2）
    pub compact_max_retries: usize,
    /// 记忆自动检索条数（默认 0 = 关闭；未来功能）
    pub memory_auto_retrieve: usize,
    /// 分层开关（子 agent 精简策略用；默认全开）
    pub include_environment: bool,
}
```

层级：`wem.json [agent].context_policy`（全局默认）< `AgentConfig.context_policy`（per-agent 覆盖）< 代码默认值。tool result 截断分档（4K/8K/16K）**不**暴露——它是窗口大小的派生函数，暴露给了配错的自由度。

## 记忆层（预留）

两个通道（未来再进一步开发，MVP 只留接口位）：

1. **自动附着**：组装管线的记忆 provider——按触发消息检索知识库相关块注入。MVP 空实现（memory_auto_retrieve = 0 恒关闭）
2. **工具主动检索**：agent 显式调用知识库工具（document_list / document_read / document_search——现有 knowledge_ops 即雏形）

## 实施映射

| 现状 | 去向 |
|---|---|
| `compressor.rs`（ContextManager 截断+摘要） | 并入 `agent/context/` 模块 |
| `prompt.rs` 的 build_system_prompt | 组装逻辑并入 ContextManager；静态模板留下 |
| loop_runner 的 prepare_turn 三段 | 删除；loop 调 `assemble()` |
| loop 的 `current_context_used`（AtomicU32） | 迁入 budget + calibrate |
| AgentEvent::Usage 发射点 | 从 ContextManager snapshot 出 |
| `get_context_remaining` 工具 | （已删：上下文感知归 ContextManager 装配职责，不对模型暴露工具） |
| TUI send_pending_message 的环境拼接 | **删除**；环境经 update_context 通道进组装器 |
| web 端同类拼接 | 同上（若存在） |

## 实施边界

落地：三职责实体、组装管线（基底/环境/历史三层）、压缩预判 + boundary、计量校准 + snapshot、ContextPolicy 三级配置、环境注入规则（初始快照 + update 通道）、TUI/web 环境拼接退役。

不落地：记忆自动附着（空位）、群聊多 agent 视角过滤（actor 字段预留）、移动端策略（policy 机制就位）、trait 抽象（触发条件见「接口形态」一段）。

**v2 待实施清单**（按序）：soft/hard 双阈值与 compact_model 等 policy 新字段；共用触发检查（calibrate + assemble 出口）；后台压缩任务（快照拷贝、会话级取消令牌、待应用槽）；assemble 开头应用检查；压不动计数与警告；压缩状态字段（协议 + 状态栏标记）。实施时同步压缩「每 loop 组装一次」等旧表述（实际为每 step 组装）。

---

**上一篇** [02-architecture.md](02-architecture.md) 讲了循环怎么转；这一篇讲循环每转一圈要递给模型的那份上下文是谁准备的。**下一篇** [04-persistence.md](04-persistence.md)——这些内容落盘之后，怎么再从盘上把「当前对话」重新长出来。
