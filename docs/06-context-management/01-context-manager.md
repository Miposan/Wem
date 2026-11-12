# 上下文管理器

每个模型调用前，AgentRuntime 都要回答同一个问题：这一步发给模型什么。

消息历史里是发生过的事实，不能原样当请求：rewind 和压缩之后，有些事实已经不再有效；环境是当前状态，恢复进程时拿不到旧值；工具声明必须和本轮执行使用同一份；请求还不能超过模型窗口。ContextManager 的工作就是把这些输入整理成一份合法、可预算、可重放的模型请求。

这里的 Step 指一次模型调用的准备与发送。模型返回工具调用后，工具执行会写入新的消息，下一次模型调用就是下一个 Step。

## 分层

上下文域分成五块。前两块是数据，后三块是过程。

| 名字 | 职责 |
|---|---|
| `AgentMessageLog` | 持久 Message 列表，记录对话、压缩、清空、回退和运行结束；`MessageIndex` 是从列表派生的分类索引 |
| `ContextWindow` | 一个 Agent 的内存工作窗口，保存恢复、追加和折叠后的有效消息 |
| `pipeline` | Step 前的有状态准备：应用压缩结果、处理预算、采集环境、加载说明书、解析工具 |
| `composer` | 纯组装：出口验证、token 估算、把内部消息投影成 Provider 消息 |
| `AssembledContext` | 一个 Step 的冻结产物，交给 Provider 客户端 |

`ContextManager` 是门面。AgentRuntime 持有它，也持有它的窗口、用量状态和压缩状态；外部调用只需要 `assemble`、`append_message`、`calibrate` 这些入口。

```mermaid
flowchart LR
    log["AgentMessageLog<br/>append-only 事实"] -- "装载 / 重放" --> window["ContextWindow<br/>当前有效消息"]
    window --> pipeline["pipeline<br/>有状态与异步准备"]
    env["环境快照<br/>git / 文档 / IDE"] --> pipeline
    doc["项目说明书<br/>AGENTS.md"] --> pipeline
    store["AppRegistry<br/>进程级工具箱"] --> pipeline
    pipeline --> composer["composer<br/>验证 / 估算 / 投影"]
    composer --> context["AssembledContext<br/>冻结的 Step 输入"]
    context --> provider["Provider 客户端"]
    provider -- "真实 usage" --> manager["ContextManager<br/>计量校准"]
```

## ContextWindow

窗口里只有这个 Agent 此刻应该看见的消息。主 Agent 和子 Agent 各有一套上下文：主 Agent 从自己的日志派生，子 Agent 也从自己的日志派生，互不混写。

窗口有三个来源：

1. 恢复时装载：读取 `AgentMessageLog` 的 Message 列表和历史操作，应用操作得到有效视图，然后调用 `set_window` 整体放入。
2. 执行中追加：用户输入、助手回复、工具结果先写日志，再调用 `append_message` 进入窗口。
3. 压缩折叠：窗口变成“摘要 + 保留尾部 + 压缩期间新增的消息”。

清空对话时，窗口、用量状态和压缩状态一起归零；策略、用户上下文和项目说明书保留，因为它们还是这个会话的属性。

窗口里的 `Message` 带来源。来源不是标签装饰，它决定三件事：投影到 `User`、`Assistant` 还是 `System`；超长工具结果能不能截断；用量统计归到哪一类。环境更新也会带上来源，但它只进入本次候选消息，不写入窗口，也不落日志。旧环境值对下一步没有价值，恢复时重新采集才是准确值。

## 一个 Step 怎么组装

AgentRuntime 在调用前先按当前模型设置窗口上限，然后把请求交给 `ContextManager::assemble`。窗口上限优先取模型声明的 `ctx`，没有声明时用默认 200k。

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
    P->>P: 超过 hard 线则同步压缩
    P->>P: 采集环境 / 加载说明书 / 解析工具
    P->>M: system + 候选消息 + 工具集
    M->>M: 验证 / 估算 / 投影
    M-->>C: AssembledContext
    C-->>R: 返回冻结输入
    R->>V: 发起生成
    V-->>C: 返回真实 usage 校准
```

具体顺序如下。

1. 对照当前模型与上下文策略。模型名或策略变化会推进压缩代际并作废在途结果。
2. 应用就绪压缩。后台摘要可能在上一轮已经完成，但结果只在 Step 边界生效，避免把 `tool_use` 和 `tool_result` 拆开。只有任务代际仍匹配的结果才能写入 `compact_boundary` 并折叠窗口；结果过期就丢弃。
3. 检查 hard 线。估算超过窗口的 85% 时，先同步压缩再组装，避免发出一个已知超窗的请求。压缩没有进展时保留现状并继续，防止死循环。
4. 采集环境。第一次组装把环境快照放进 system 尾部；之后环境变化生成一条更新消息，追加在候选消息末尾。稳定内容放前面是为了保住 prompt cache，变化内容放后面是为了少破坏缓存。
5. 加载项目说明书。第一个 Step 读一次 `AGENTS.md` 系列文件，之后缓存在 ContextManager 里。
6. 解析工具。进程级 `AppRegistry` 按当前 Agent 的角色和白名单解析出 `AgentToolSet`。这个集合会被冻结进本次产物，模型看到的声明和后续执行使用同一份。
7. 组装 system。静态模板、工具说明、项目说明书和初始环境段合成为 `system` 字符串；配置了覆盖提示词时使用覆盖值。
8. 纯组装。`composer` 截断过长的工具结果，修正孤儿工具调用和孤儿工具结果的配对，估算 token，再把带来源的内部消息投影为 Provider 使用的消息。
9. 更新计量。Composer 冻结的估算写入 `AssembledContext`，ContextManager 同时按来源重算用量分布。Provider 返回真实 usage 后，再用 `calibrate` 校准估算漂移。

## AssembledContext

```rust
pub struct AssembledContext {
    pub system: String,
    pub messages: Vec<ProviderMessage>,
    pub tool_set: AgentToolSet,
    pub estimated_tokens: u32,
}
```

它是一个 Step 的完整输入。构造完成后不再修改：工具声明和工具执行不会在半途变成两份；模型容灾切换可以复用同一份请求；本地估算也不会随着状态更新漂移，变成“发送时一个数、执行时另一个数”。

`estimated_tokens` 是本地估算，不是计费结果。它用于压缩决策和界面上的上下文占用；Provider 返回真实 usage 后，ContextManager 会用真实值校准后续判断。OpenAI、Anthropic 和 Responses 的协议差异由 Provider 客户端处理，它们消费的都是这份统一输入。

## 压缩

压缩解决的是窗口不够用，不是删除历史。物理日志不改写；当前窗口换成摘要和保留尾部，日志里追加一个边界事实。

```mermaid
flowchart LR
    soft{"用量达到 soft 线<br/>默认 75%"} --> snap["复制窗口快照"]
    snap --> summary["后台生成摘要"]
    summary --> pending["结果等待 Step 边界"]
    pending --> apply["写入 compact_boundary<br/>折叠窗口"]
    apply --> next["保留下一步使用的<br/>摘要 + 尾部 + 新增消息"]

    hard{"组装前超过 hard 线<br/>默认 85%"} --> sync["同步压缩<br/>不让超限请求出门"]
```

后台压缩拿 `base_len` 记录快照基准。摘要完成前如果窗口又追加了消息，应用时会保留 `base_len` 之后的新增部分。保留尾部的来源从原窗口对应位置找回，压缩产物本身不重复携带来源。

每个后台任务是压缩代际里的一个任务 ID。手动压缩、清空、回退、模型切换和上下文策略切换都会推进代际；旧任务完成时如果代际已经不匹配，结果直接丢弃，不进入待应用槽，也不能覆盖新窗口。`HistoryAction::Compact` 持久化同一个 `base_len`，所以进程恢复后的重放与内存应用遵循同一差量语义。

如果应用压缩后用量仍高于 soft 线，说明这次压缩没有带来有效收益。连续两次无收益后发出警告，并停止自动压缩；继续压大概率只是重复消耗，换更大窗口的模型更合理。手动压缩仍然可以执行。

## 恢复

进程重启后，持久事实在日志里，运行期判断重新来。

装载 Agent 时，日志重放出当前窗口；环境重新采集；项目说明书重新加载；工具按当前注册表和配置重新解析；模型窗口按当前模型声明重设。后台压缩的运行中状态不落盘，未写入边界的摘要结果会丢弃，因为日志里没有这个事实，不能凭内存残留修改恢复后的窗口。

这样恢复后的第一步与普通 Step 走同一条组装路径，不需要为“刚启动”准备另一套规则。
