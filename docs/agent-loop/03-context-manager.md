# ContextManager 设计（上下文管理器）

> 状态：定稿。2026-08-15 成文。承接 Session 模型（[../02-session-model.md](../02-session-model.md)）的「材料 / 组装 / 执行」三层——本文定义组装层。
> 实现与本文冲突时，要么改实现要么改文档并注明原因。

## 参照系：四家的压缩与计量（2026-09-06 补）

**压缩时机，防线往后备得越深越安全。** Codex 布了三道防线：发请求前本地估算、响应里读服务端实测用量、真撞上 ContextWindowExceeded 报错时兜底——兜底的关键动作是把本地估算账直接填满到窗口上限，否则同一条超限请求会被反复重试。Claude Code 在每次循环迭代的入口跑多级压缩流水线，真撞上 prompt too long 错误还有两阶段恢复。dsh 把压缩压力放在 agent/pre-step 瀑布（请求推导前施压），超限错误走 agent/request-error 瀑布统一处理。我们的现状是第一道：行动前组装时预判（估算超阈值先压再组装）。已规划的增强：报错兜底 + 记账填满。

**摘要质量，结构化程度决定恢复能力。** Pi 的 checkpoint prompt 是固定六段（Goal / Constraints / Progress / Key Decisions / Next Steps / Critical Context），明确写给「下一个接手的 LLM」看——本设计的 checkpoint 提示词即源于此，已落地。Pi 还有两条我们没做的：二次压缩不从头再摘，而是按 UPDATE_INSTRUCTIONS 把新进展并进原有结构；每次压缩记录本次涉及的 readFiles / modifiedFiles，多轮压缩间累计继承，文件操作史不丢。这两条是压缩质量的下一个台阶。

**计量，双轨是共识。** Codex 的「估算 → 实测 → 报错」三档其实就是双轨加兜底；Claude Code 每次成功调用即累加、按 input/output/cache 等类别分计、可跨 resume 接续；dsh 的 token-meter 是「实测锚点 + 启发式增量」——游标记录消耗到第几条事件，最近一次真实 usage 作锚点，锚点之后的新增内容用启发式估。本设计的 calibrate（provider 真实 usage 对账）+ reestimate（全量字符重估）+ snapshot 取二者较大值，正是同一思路；差异在分账粒度（我们还没有 cache 类拆分）与持久化（Claude 和 dsh 的计量可跨重启，我们的 UsageState 在内存里）。

## 定位与职责：四合一

**ContextManager 是为 agent 服务的特殊实体：每次 agent 行动（turn）前的上下文，由它全权处理。**

四职责合一（数据耦合决定不可拆：压缩需要计量、压缩改写组装输出、统计计量组装产物）：

| 职责 | 吸收自 | 说明 |
|---|---|---|
| 组装 | prompt.rs 组装段 + loop 的 prepare_turn | 来源分层管线 + 预算仲裁 |
| 验证 | （2026-08-20 新增）组装出口产物质检 | tool_use↔tool_result 配对、超长 tool_result 截断修正；未来 hook/记忆注入后的结构校验也归这里 |
| 压缩 | compressor.rs 整体 | LLM 摘要 + boundary 追加（自身的预算手段） |
| 计量 | loop 的 `current_context_used` + Usage 事件 | 估算 + provider 真实 usage 校准，快照单一来源 |

**实例粒度：per-agent**（群聊下每个 agent 各自的预算 / 压缩状态；boundary 事件已带 agent_id）。
不持久化——状态从事件流派生（boundary 在流里，用量可从 usage 事件重算）。
实施注记：由 SessionManager 的 ActiveRoom 持有（而非 AgentRuntime 字段）——assemble 含
provider 长 await，必须与 runtime 锁分离，避免阻塞审批/去重等运行时操作。

**接口形态：struct + ContextPolicy**（不用 trait）。理由：策略差异目前是参数级
（threshold / keep_tail / 分层开关），不是行为级；struct → trait 单向便宜，反向昂贵。
**抽 trait 的触发条件**（写死，防摇摆）：组装流程出现结构性分叉且 policy 开关表达不了
（如第三方组装策略插件化）时再抽。

## 接口

```rust
/// 上下文管理器（组装 + 压缩 + 计量；per-agent 实例）
pub struct ContextManager {
    policy: ContextPolicy,      // 行为参数（见 §六）
    max_context_tokens: u32,
    budget: UsageState,         // 估算 + provider 校准的用量状态
}

impl ContextManager {
    /// 行动前：组装本次 turn 的完整上下文。
    /// 预算预判（行动前压缩）：估算超阈值 → 先压缩（boundary 追加）→ 再组装。
    /// 永远不带超限上下文去调 LLM。
    pub async fn assemble(&mut self, req: AssembleRequest) -> AssembledContext;

    /// 行动中：追加工具结果（更新计量；预算吃紧只标记，下轮组装时压缩）
    pub fn append_tool_result(&mut self, result: &ToolResult);

    /// 计量校准：provider 返回真实 usage 时对账（估算漂移纠正）
    pub fn calibrate(&mut self, usage: TokenUsage);

    /// 快照：get_context_remaining 工具 + TUI ctx% + AgentEvent::Usage 的单一来源
    pub fn snapshot(&self) -> UsageSnapshot;
}

pub struct AssembleRequest {
    pub session_id: String,
    pub actor: ActorId,                 // 视角（群聊 @ 过滤预留）
    pub user_msg: Message,              // 触发消息
    pub agent_config: AgentConfig,      // 能力（工具白名单 → tool_defs）
    pub environment: EnvironmentState,  // 环境快照（调用方采集，组装器消费）
}

pub struct AssembledContext {
    pub system: String,                 // 静态基底 + 初始环境快照
    pub messages: Vec<Message>,         // 历史派生视图 + 环境更新注入 + 新消息
    pub tool_defs: Vec<ToolDef>,
    pub usage: UsageSnapshot,
}
```

**重组频率：每 turn 组装一次**；turn 内多步（工具循环）只增量追加结果，不重组。

实现注记（2026-08-22 校对）：`append_tool_result` 与 `calibrate` 当前是简化实现——
估算在每次 assemble 时全量重算（无增量状态），calibrate 只记录 provider 真实值作
snapshot 的下限锚点。接口形状不变，增量计量在预算吃紧成为实际问题时再补。

## 组装管线：来源分层

```
① 基底     静态角色 + 工具说明（随白名单重建）
② 环境     初始快照进 system + 变化走 <environment-update> 消息注入（§四）
③ 记忆     knowledge 检索附着（预留位，MVP 空实现，§七）
④ 历史     room 派生视图（derive_messages + 压缩投影）
⑤ 仲裁     token 预算不够时按优先级从尾砍：
           近期对话 > 任务记忆 > 环境更新 > 远期摘要
```

## 环境注入规则：频率 × 时效

按两个维度分类：**变化频率 × 时效敏感性**（变化是否必须立即被模型感知）：

| 项 | 频率 | 时效敏感 | 策略 |
|---|---|---|---|
| git 分支 / 工作目录 | 低 | 低（过期无害） | 初始快照进 system；变化时也注入更新（便宜） |
| 权限模式 | 低（未来多模式后中频） | **高**（过期 = 模型越权行为） | 初始快照 + **变化即时注入**，下一轮生效 |
| 打开的文档 | 中 | 高（上下文相关性） | 初始快照 + 变化即时注入 |
| 时间 | 高 | — | **不注入**，模型经 current_time 工具自查 |

一句话规则：**除时间外，变化时都注入更新；频率只决定进不进初始快照。**

反面模式（禁止回归）：把环境信息拼进用户消息文本——永久进历史、旧值烧 token、
变化延迟生效（Wem 旧实现的坑，已列入退役清单）。

## 压缩与计量

- **触发**：行动前组装时预判（估算用量 > 窗口 × compact_threshold）→ 先压再组装
- **动作**：追加 `compact_boundary` 事件（含摘要 Message），**历史永不改写**（Session 模型 §三）
- **配对不变量**：boundary 只落在 tool_use↔tool_result 配对完整边界（压缩侧的边界保证）；
  组装出口的配对保证（移除孤儿 tool_use）在 validate 模块——两道关各管一段
- **计量**：字符估算（现状算法）+ provider 真实 usage 每轮对账校准；
  snapshot 是 context% 显示的唯一真数

## ContextPolicy：三级配置

```rust
pub struct ContextPolicy {
    /// 压缩触发阈值（占窗口比例，默认 0.85）
    pub compact_threshold: f32,
    /// 压缩保留尾部消息数（默认 4）
    pub compact_keep_tail: usize,
    /// 记忆自动检索条数（默认 0 = 关闭；未来功能）
    pub memory_auto_retrieve: usize,
    /// 分层开关（子 agent 精简策略用；默认全开）
    pub include_environment: bool,
}
```

层级：`wem.json [agent].context_policy`（全局默认）< `AgentConfig.context_policy`（per-agent
覆盖）< 代码默认值。tool result 截断分档（4K/8K/16K）**不**暴露——它是窗口大小的派生函数，
暴露给了配错的自由度。

## 记忆层（预留）

两个通道（未来再进一步开发，MVP 只留接口位）：
1. **自动附着**：组装管线的记忆 provider——按触发消息检索知识库相关块注入。
   MVP 空实现（memory_auto_retrieve = 0 恒关闭）
2. **工具主动检索**：agent 显式调用知识库工具（document_list / document_read /
   document_search——现有 knowledge_ops 即雏形）

## 实施映射

| 现状 | 去向 |
|---|---|
| `compressor.rs`（ContextManager 截断+摘要） | 并入 `agent/context/` 模块 |
| `prompt.rs` 的 build_system_prompt | 组装逻辑并入 ContextManager；静态模板留下 |
| loop_runner 的 prepare_turn 三段 | 删除；loop 调 `assemble()` |
| loop 的 `current_context_used`（AtomicU32） | 迁入 budget + calibrate |
| AgentEvent::Usage 发射点 | 从 ContextManager snapshot 出 |
| `get_context_remaining` 工具 | 直连 ContextManager 快照 |
| TUI send_pending_message 的环境拼接 | **删除**；环境经 update_context 通道进组装器 |
| web 端同类拼接 | 同上（若存在） |

## 实施边界

落地：三职责实体、组装管线（基底/环境/历史三层）、压缩预判 + boundary、计量校准 +
snapshot、ContextPolicy 三级配置、环境注入规则（初始快照 + update 通道）、
TUI/web 环境拼接退役。
不落地：记忆自动附着（空位）、群聊多 agent 视角过滤（actor 字段预留）、
移动端策略（policy 机制就位）、trait 抽象（触发条件见 §一）。
