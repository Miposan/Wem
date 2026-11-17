# 上下文管理器

每个模型调用前，AgentRuntime 都要回答同一个问题：这一步发给模型什么。

消息历史里是发生过的事实，不能原样当请求：rewind 和压缩之后，有些事实已经不再有效；环境是当前状态，恢复进程时拿不到旧值；工具声明必须和本轮执行使用同一份；请求还不能超过模型预算。ContextManager 的工作就是把这些输入整理成一份合法、可预算、可重放的模型请求。

这里的 Step 指一次模型调用的准备与发送。模型返回工具调用后，工具执行会写入新的消息，下一次模型调用就是下一个 Step。

## 上下文额度

模型声明的上下文窗口是硬上限，Wem 还可以在这个上限内分别为主 Agent 和子 Agent 设置更小的可用额度。配置写在 `wem.json`：

```json
{
  "agent": {
    "context_limits": {
      "main_max_tokens": 200000,
      "sub_agent_max_tokens": 100000
    }
  }
}
```

两个字段都可以省略；省略或写 `0` 表示跟随当前模型窗口。实际生效值按 Agent 角色分别计算：

```text
主 Agent = min(模型窗口, main_max_tokens)
子 Agent = min(模型窗口, sub_agent_max_tokens)
```

主 Agent 的额度再大也不会超过模型窗口，子 Agent 的额度也不会继承主 Agent 的配置值。模型切换后，下一个 Turn 重新计算；有效额度变化会作废旧代际中等待应用的压缩结果。

## 分层

上下文域由两份消息数据、三段组装过程和一份观测快照组成。

| 名字 | 职责 |
|---|---|
| `AgentMessageLog` | 持久 Message 列表，记录对话、压缩、清空、回退和运行结束；`MessageIndex` 是从列表派生的分类索引 |
| `MessageView` | 一个 Agent 的有效消息列表，保存恢复、追加和折叠后的消息 |
| `ContextUnit` | 从 MessageView 派生的原子工作单元，供压缩选择边界 |
| `pipeline` | Step 前的有状态准备：应用压缩结果、处理预算、采集环境、加载说明书、解析工具 |
| `composer` | 纯组装：按结果公平限额、工具配对校验、清理空消息、按顺序生成 `ContextEntry` 并估算 |
| `ModelContext` | 一个 Step 的完整冻结输入：有序 `ContextEntry` 列表和预算统计 |
| `ContextSnapshot` | 下一次 Step 的只读预览，供界面观察，不参与执行 |

`ContextManager` 是门面。AgentRuntime 持有它，也持有有效消息、用量状态和压缩状态；外部调用通过 `assemble`、`append_message`、`calibrate` 执行，通过 `preview` 观察下一次 Step。

```mermaid
flowchart LR
    log["AgentMessageLog<br/>append-only 事实"] -- "装载 / 重放" --> view["MessageView<br/>有效消息列表"]
    view --> pipeline["pipeline<br/>有状态与异步准备"]
    env["环境快照<br/>git / 文档 / IDE"] --> pipeline
    doc["项目说明书<br/>AGENTS.md"] --> pipeline
    store["AppRegistry<br/>进程级工具箱"] --> pipeline
    pipeline --> composer["composer<br/>验证 / 估算 / 投影"]
    composer --> context["ModelContext<br/>冻结的 Step 输入"]
    context --> provider["Provider 客户端<br/>system / messages / tools"]
    provider -- "真实 usage" --> manager["ContextManager<br/>计量校准"]
    context -. "只读预览" .-> snapshot["ContextSnapshot<br/>界面观察"]
```

## 三个上下文对象

`AgentMessageLog` 是持久事实，`MessageView` 是它经过清空、回退和压缩后的有效消息列表，`ModelContext` 才是发给模型的完整上下文。主 Agent 和子 Agent 各有独立的 MessageView 与 ModelContext，互不混写。

MessageView 有三个来源：

1. 恢复时装载：读取 `AgentMessageLog` 的 Message 列表和历史操作，应用操作得到有效视图，然后调用 `set_messages` 整体放入。
2. 执行中追加：用户输入、助手回复、工具结果先写日志，再调用 `append_message` 进入视图。
3. 压缩折叠：消息列表变成“摘要 + 保留尾部 + 压缩期间新增的消息”。

清空对话时，消息列表、用量状态和压缩状态一起归零；策略、用户上下文和项目说明书保留，因为它们还是这个会话的属性。

MessageView 里的 `Message` 带发送者。发送者不是标签装饰，它决定 Provider 角色投影、超长工具结果截断和用量分类。环境更新也会带上发送者，但它只进入本次候选消息，不写入 MessageView，也不落日志。旧环境值对下一步没有价值，恢复时重新采集才是准确值。

工具相关的数据分两类：`ToolDef` 是本次 Step 冻结的工具声明，不属于历史；`ToolUse` 和 `ToolResult` 是 Message 内容块，属于对话历史。

每一步组装都会从当前 AppRegistry 重新解析出一份 `AgentToolSet`，本次 Step 的 Provider 声明和工具执行共用这份快照。两份东西按不同口径用：

- Provider 的 `tools` 参数（结构化声明）用**最新**解析结果：运行中新装的工具、MCP 刷新、`app_set_enabled` 启用的 App，下一步立即出现在声明面里，模型马上能调用；
- system 里那段工具指南是纯文本、属于缓存前缀，用**首次组装时冻结**的那一份，保证 system 逐字节不变。

压缩（本来就要重写上下文）或进程重启时，指南换成最新的，两边重新对齐。代价只有一处且不可避免：`tools` 参数变了，prompt cache 会从工具声明处作废一次。能省的是别每次都抖——所以冻结的是文字，不是能力。

解析输入包含 Agent 角色、`allowed_tools`、`enabled_apps` 和 `tool_schema_budget`。核心 coding App 直接进入声明面；`builtin:web` 与 `mcp:<server>` 这类可选 App 先通过 `app_list / app_get` 发现，再由 `app_set_enabled` 启用。已启用的可选 App 如果会突破 schema 预算，会标记为 deferred：目录仍能看到它，本 Step 声明面不展开它的 operation。

## 一个 Step 怎么组装

AgentRuntime 创建时按当前角色和模型设置有效上下文额度，装载恢复后的 MessageView 时立即估算消息用量；每个 Turn 开始前再按当前模型和角色配置重算一次。模型没有声明 `ctx` 时使用默认 200k，再与主/子 Agent 的角色额度取较小值。

```mermaid
sequenceDiagram
    participant R as AgentRuntime
    participant C as ContextManager
    participant P as pipeline
    participant M as composer
    participant V as Provider

    R->>C: assemble(request)
    C->>P: 进入 Step 准备
    P->>P: 应用就绪的后台压缩
    P->>P: 采集环境 / 加载说明书 / 解析工具
    loop 超过 hard 线且压缩仍有进展
        P->>M: system + 环境 + 候选消息 + 工具集
        M->>M: 校验顺序 / 估算
        M-->>P: ModelContext
        P->>P: 同步压缩消息
    end
    P-->>C: 冻结的 ModelContext
    C-->>R: 返回冻结输入
    R->>V: system / messages / tools
    V-->>C: 返回真实 usage 校准
```

具体顺序如下。

1. 对照当前模型与上下文策略。模型名或策略变化会推进压缩代际并作废在途结果。
2. 应用就绪压缩。后台摘要可能在上一轮已经完成，但结果只在 Step 边界生效，避免把 `tool_use` 和 `tool_result` 拆开。只有任务代际仍匹配的结果才能写入 `compact_boundary` 并折叠消息列表；结果过期就丢弃。
3. 采集环境。第一次组装建立环境基线；之后环境变化形成更新项，放在历史消息之后。稳定内容靠前以保住 prompt cache，变化内容靠后以减少缓存失效。
4. 加载项目说明书。第一个 Step 读一次 `AGENTS.md` 系列文件，之后缓存在 ContextManager 里。
5. 解析工具。进程级 `AppRegistry` 按当前 Agent 的角色和白名单解析出 `AgentToolSet`。这个集合会被冻结进本次产物，模型看到的声明和后续执行使用同一份。
6. 组装 System。身份、规则、工具指南和项目说明书合成为 System 环境项；配置了覆盖提示词时使用覆盖值。
7. 纯组装。`composer` 把一条工具结果消息的总额度公平分给其中每个调用结果，修正工具调用与结果配对，清理修复后变空的消息，再按顺序生成 `ContextEntry`。完整结果落盘时使用结构化 artifact 引用，不受正文裁剪影响。
8. 检查 hard 线。对 System、工具 schema、环境项、Hook 和消息的完整估算超过预算的 85% 时，同步压缩消息并重新组装。压缩没有进展时保留现状，防止死循环。
9. 更新计量。ContextManager 按环境项和消息分别重算用量。Provider 返回真实 usage 后，再用 `calibrate` 校准估算漂移。

## ModelContext

```rust
pub struct ModelContext {
    pub entries: Vec<ContextEntry>,
    pub estimated_tokens: u32,
}

pub enum ContextEntry {
    System(String),
    ToolSet(AgentToolSet),
    Runtime { initial: bool, content: String },
    Hook(Message),
    Message(Message),
}
```

它是下一次模型调用的完整输入。顶层只有两类：

| `ContextType` | `ContextEntry` | 内容 |
|---|---|---|
| `Environment` | `System` | 身份、规则、工具指南、项目说明书 |
| `Environment` | `ToolSet` | 本 Step 完整工具声明和 generation |
| `Environment` | `Runtime` | 首次工作区基线，或后续变化 |
| `Environment` | `Hook` | 本 Step 的 Hook 注入 |
| `Message` | `Message` | 用户、助手、工具结果等对话内容 |

`System` 和 `ToolSet` 是固定前缀；首次 `Runtime` 紧跟其后。消息开始后只能再出现 `Runtime` 更新或 `Hook`，不能回头插入固定前缀。组装器校验顺序，非法输入直接报错。

`ModelContext` 构造完成后不再修改：工具声明和工具执行不会在半途变成两份；模型容灾切换可以复用同一份请求；本地估算也不会随着状态更新漂移。

Provider 只需要三种投影：`System` 和首次 `Runtime` 合成 system 字段；`ToolSet` 提供工具声明；其余可见项按原顺序投影为消息。System 和工具声明不混入 Provider 消息列表。

`estimated_tokens` 是本地估算，不是计费结果。它用于压缩决策和界面上的上下文占用；Provider 返回真实 usage 后，ContextManager 会用真实值校准后续判断。OpenAI、Anthropic 和 Responses 的协议差异由 Provider 客户端处理，它们消费的都是这份统一输入。

## ContextSnapshot

`ContextSnapshot` 直接回答“下一次 Step 会带什么”。它包含当前模型、按实际顺序排列的 `ContextEntry`、环境与消息统计、工具面 deferred 状态，以及 `system / tools / runtime / hooks / messages / total / budget` 用量。

快照还带 `last_usage` 和最近 20 条 `recent_usage`。每条样本记录 Provider 的 input、output、cache read、cache creation，以及当时上下文各组成部分的估算。样本只保存在 ContextManager 内存中，最多保留 64 条，预览不追加样本，Session 冷却或 daemon 重启后清空。

预览调用 `preview`：沿用实际组装的 System、工具解析、环境差异和消息验证，但不执行压缩、不修改环境基线、不调用模型。因此观察不会改变运行状态。

## 压缩

压缩解决的是预算不够用，不是删除历史。物理日志不改写；MessageView 换成摘要和保留尾部，日志里追加一个边界事实。

压缩分层执行，**先用不花模型的减法，压不够才起摘要**。依据是 SWE-bench 上的对比（The Complexity Trap）：直接遮蔽工具观察，成本约为一半，解决率与 LLM 摘要相当。所以顺序是：

| 层 | 动作 | 花模型调用 | 触发 |
|---|---|---|---|
| 0 | 重复只读结果折叠（同工具同参数结果一致折成一行） | 否 | 每次组装 |
| 1 | 热区外的旧工具结果折叠成一行指路 | 否 | 过 hard 线 |
| 2 | 结构化摘要 + 保留尾部 | 是 | 第 1 层压完仍超线 |

第 1 层（masking）折叠热区之外、正文达到 1200 字节的工具结果：正文换成一行指路，写明字节数，并提示用 history_search 取回原文；错误结果永不折叠（它是证据）；热区按 token 从尾部往回数，与压缩保留尾部同一个量级。折叠只发生在派生的 ModelContext 里，账本一个字不动，所以既不花模型调用，也不产生二次生成物，也不可逆地丢内容——这一点比组装出口的"超长截断"强，后者截完就没了。

第 1 层只在过 hard 线时启用，因为它改前缀：平时动它等于每轮都付一次缓存重建，有压力时改一次才划算。

```mermaid
flowchart LR
    soft{"用量达到 soft 线<br/>默认 75%"} --> snap["复制消息快照"]
    snap --> summary["后台生成摘要"]
    summary --> pending["结果等待 Step 边界"]
    pending --> apply["写入 compact_boundary<br/>折叠消息列表"]
    apply --> next["保留下一步使用的<br/>摘要 + 尾部 + 新增消息"]

    hard{"组装前超过 hard 线<br/>默认 85%"} --> sync["同步压缩<br/>不让超限请求出门"]
```

压缩边界先由 `ContextUnit` 决定。包含 `ToolUse` 的 assistant 消息和紧随其后的 `ToolResult` 是一个原子 `ToolBatch`；用户输入、纯文本回复、checkpoint 和其他消息各自成单元。尾部至少保留 `compact_keep_tail` 个完整单元，再按 `clamp(预算 × 15%, 8k, 32k)` 的 token 目标向前回填。单元不会被拆开，因此不会出现一侧是 `ToolUse`、另一侧是 `ToolResult` 的折叠结果。

后台压缩拿 `base_len` 记录快照基准。摘要完成前如果 MessageView 又追加了消息，应用时会保留 `base_len` 之后的新增部分。保留尾部的发送者从原列表对应位置找回，压缩产物本身不重复携带发送者。

摘要输入是增量的：如果待压缩前缀里已有 `MessageKind::Compact`，旧 checkpoint 之前的历史不再重复送入摘要模型；输入变成“上一版 checkpoint + checkpoint 之后的新增事实”。提示词要求保留仍有效的目标和约束、合并重复进展、移动已完成事项、删除失效下一步，并继承 `Files touched`。大工具结果只保留 artifact 引用，不复制全文。

每个后台任务是压缩代际里的一个任务 ID。手动压缩、清空、回退、模型切换和上下文策略切换都会推进代际；旧任务完成时如果代际已经不匹配，结果直接丢弃，不进入待应用槽，也不能覆盖新消息列表。`HistoryAction::Compact` 持久化同一个 `base_len`，所以进程恢复后的重放与内存应用遵循同一差量语义。

如果应用压缩后用量仍高于 soft 线，说明这次压缩没有带来有效收益。连续两次无收益后发出警告，并停止自动压缩；继续压大概率只是重复消耗，换更大预算的模型更合理。手动压缩仍然可以执行。

## 恢复

进程重启后，持久事实在日志里，运行期判断重新来。

装载 Agent 时，日志重放出当前 MessageView；环境重新采集；项目说明书重新加载；工具按当前注册表和配置重新解析；上下文额度按当前 Agent 角色和模型窗口重算。后台压缩的运行中状态不落盘，未写入边界的摘要结果会丢弃，因为日志里没有这个事实，不能凭内存残留修改恢复后的消息列表。

这样恢复后的第一步与普通 Step 走同一条组装路径，不需要为“刚启动”准备另一套规则。
