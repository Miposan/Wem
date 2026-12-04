# 从零理解：引擎、业务、档

先不讲接口，讲三样东西是什么、为什么要分开。

## 一台机器，三样东西

把 agent 想成一台机器：

- **引擎**：会跑一轮的那部分。读一句话、决定怎么做、调工具、把结果记下来。它像汽车发动机，只管转，不管装在哪辆车上。
- **业务**：知道「这是谁的对话、能做哪些事、记在哪里」的那部分。它像车身，决定这台机器装在什么车上、给谁开。
- **档**：一组参数。发动机转速上限、座椅位置、导航偏好。换一组参数，同一台机器开起来不一样。

现在的问题是：发动机和车身焊死了。引擎直接伸手去拿「会话的队列」「权限引擎」「账本」——它认识「会话」这个概念。

焊死的代价：想造第二辆车（比如后台自动整理笔记，不需要会话、不需要窗口），得把整台车拆了。

## 缝画在哪

引擎只需要外面回答五个问题：

- 模型怎么调
- 内部消息怎么翻成模型能读的
- 工具怎么执行
- 事件发给谁
- 上下文要不要压、怎么压

这五个问题定义成接口，**引擎在下、业务在上**：接口写在引擎这边，业务实现后交进来。引擎从此不认识「会话」，只认识这五个「谁」。

两件事**不进引擎**，它们是业务挂在钩子上的：

- **权限**：这事能不能做。它在工具执行前拦一道，拒绝就停。
- **账本**：过程存哪。引擎不写盘，业务监听「消息结束」事件落盘。

## 为什么要分

分了之后能做三件现在做不了的事：

1. **同一台引擎跑不同角色**。主 agent 全量工具，审阅 agent 只读，子 agent 窄集——换档就行，不改代码。
2. **第二种用法出现时不用重写**。后台任务、计划器、无界面运行，都接同一套接口。
3. **能做实验**。两个档跑同一批任务，比成功率与成本；结果能存、能复现。

不分的话，这三件都得改内核。

## 三条铁律

- **依赖只往下**。引擎不认识业务，业务认识引擎。反过来一行都不行。
- **形状只有一份**。引擎与业务之间传的东西，定义只在接口里，两边都从它取。
- **能配的配，不能拼的不拼**。参数（压缩阈值、并发数、工具白名单）放档里让人调；循环顺序、账本怎么写、权限怎么判，拼了就坏，不给配。

## 顺序

不要一次做完。先抽最薄的（事件出口，纯搬家），再抽模型调用，再抽工具执行（这一刀最值钱，引擎从此拿不到工具本体），最后抽上下文。每一步行为零变化，测试一条不改全过。

---

# 可装配 harness

harness 是内核跑一轮对话的那套骨架加策略：取输入、装配上下文、调模型、执行工具、写账本、判要不要继续。

## 怎么用：三步

### 第一步：在哪写

档写在 wem.json 的 profile 段里，一段一个档：

`json {   "profile": {     "default": { "compact_threshold": 0.85, "max_tool_concurrency": 8 },     "reviewer":  { "tools": ["read_file", "grep", "glob"] }   } } `

不写就是今天的行为：每个字段都有缺省，缺省值等于现在代码里的常量。

### 第二步：改了之后发生什么

保存 wem.json，daemon 的配置监听器在 300 毫秒内重读。重读先过校验：压缩线要在 0.5 到 0.95 之间，并发数要在 1 到 32 之间，工具名要在注册表里存在。越界或写错名字，启动或重载当场报错，不会带病运行。

校验通过后，新起的会话用新档；已经在跑的会话不变，下一轮才生效。

### 第三步：怎么确认现在用的是哪一档

两个地方看：

- /status 里有一行「profile: default」，显示当前会话用的是哪个档
- wem profile show 列出所有档与每个字段的值，缺省的标灰

想临时换一个：wem --profile reviewer，只对这次启动生效，不改文件。

### 字段一览（第一版只有这些）

- 压缩：compact_threshold、hot_window_floor_tokens、mechanical_fold（要不要机械折叠）
- 执行：max_tool_concurrency、result_budget_ratio（单条结果占窗口的比例）
- 派发：sub_agent_concurrency、sub_agent_tools（子 agent 工具白名单）
- 工具：tools（这个档能用哪些工具，缺省是全集）

每个字段旁边都写它防什么。比如 hot_window_floor_tokens 防的是「一批并行工具把热区占满，压完当场又贴回线上」。

### 现在还没有的

- 项目级档（.wem/profile.toml）、会话级覆盖：等有真实需求再加
- 档的导入导出与分享：先做文件，不做商店
- hook 命令：它不是参数，是另一件事，单独一笔

---

## 一、骨架：不能组装

- 循环顺序。顺序错一步，账本与视图就不同源
- 账本写入。追加事实、压缩边界换算、崩溃恢复，这是数据不丢的保证
- 事件序号与续传。epoch 加 seq 是断线不丢事件的基础
- 权限门。放行必须拿到 Clearance，配置不能绕开类型
- 工具调用与结果配对。乱序或孤儿结果会让 provider 报 400

五条都有测试钉着，属于架构不变量，不进配置文件。

## 二、策略：可以组装

- 上下文装配顺序。pipeline.rs 写死，可配成哪些段要、什么顺序
- 压缩判据与手段。decide.rs 一条枚举，可配阈值、热区比例、用不用摘要
- 工具执行前后处理。三类固定 hook，可挂任意处理器
- 工具集与白名单。已可配，缺子 agent 级覆盖
- 子 agent 派发策略。可配并发数、隔离方式、模型
- 失败处理。可配重试次数、退避、要不要切备选
- 模型路由。可配主模型、备选、温度、思考档位
- 循环边界动作。LoopEnd 只发事件，可挂处理器

八项里只有三项现在值得做成可配：压缩参数、hook 命令、子 agent 并发。其余等真出现第二种形状。

## 三、外观：可组装但不在 harness 里

消息渲染、命令、快捷键、主题都在客户端。pi 的扩展大半在这一层，因为它是单进程；我们内核与客户端隔着协议。

## 四、做法

- 把策略抽成 trait，只抽真有变化的，不抽循环本身
- 装配从代码搬到配置，加策略不改内核
- 会话级覆盖：子 agent 跟主 agent 可用不同工具集与压缩策略

## 五、代价

- 组合爆炸。三个挂点各三种策略就是二十七种，只能测单个策略正确加挂点契约
- 配置错误变成运行时错误
- 诱导过度设计，harness 变成配置解释器

## 六、参数可调不等于策略可换

把数字搬进配置，用户能调能实验，但策略形状还是我们定的那一个。前者现在就能做：压缩阈值、热区下限、并发数、hook 命令。后者等真出现第二种形状。

## 七、意义

组装 harness 是让别人不改内核就能改行为。四种情况有意义：一个内核跑多种角色、不同用户不同默认、做实验、第三方发配置。

只有一种用法、策略没真实差异、没人做实验时，它是纯负担。

## 八、Profile：把装配方法存成档

装配方法要能保存、复用、持续维护，载体叫 Profile（配置档），不叫包。

为什么是 Profile：它说的正是「一组命名的参数值，可以切换、可以版本化、可以分享」，而且在构建工具里早是标准词（Cargo 的 profile.dev、Maven 的 profile），开发者一看就懂。「包」暗示里面装着东西、和依赖包撞车、说不出「可切换的默认值」这层意思。

档里装四类东西：

- 压缩参数。阈值、热区比例、用不用机械折叠、摘要预算
- 执行参数。工具并发上限、单条与批预算比例、重试与退避
- 派发参数。子 agent 并发数、工具白名单、模型路由
- 挂载命令。hook 事件到命令的映射，以及 system prompt 片段

不装骨架。循环顺序、账本写入、权限门、事件序号不进档，装进去就允许用户造出坏 agent。

三级作用域，加载顺序固定为内置默认、用户级、项目级、会话级，后者覆盖前者：

- 项目级 .wem/profile.toml，跟代码一起进 git
- 用户级 ~/.wem/profile/*.toml，个人的习惯，跨项目复用
- 会话级，运行时覆盖，子 agent 可以用另一个档

启动时校验。写错键名立刻报，不留到运行时。

复用靠名字和版本：能 diff、能 A/B（两个档跑同一任务集）、能发布。这是做实验缺的那块基础设施，没有档，实验结果没法沉淀。

三条要守住：

- 档是数据不是代码。只有参数与命令引用，不含可执行逻辑，否则就变成插件系统，跨语言、沙箱、ABI 全来了
- 先做文件不做商店。等有人真想分享再谈分发
- 默认档必须永远存在。所有字段可缺省，缺省等于现在的行为，否则会出现「没有档就跑不起来」

叫 Profile 还有一个附带好处：「档」和「包」自然分开。档是数据，包是分发单位。以后真要做分享，装进来的是一个档，不是一个会执行的包。

第一步不用建档格式。先把压缩、并发、hook 命令三组参数搬进配置，档就是这几个键的集合；参数齐了再加 profile 段落与 name、version，档自然长出来。

## 九、引擎与业务的边界

参照 pi-agent-core：引擎四个文件，状态只有 messages 与 tools 两个数组，零持久化、零权限、零会话概念。

它靠三招做到不认识业务：

- 接口全定义在引擎侧，业务实现后构造时交进来，引擎不 import 任何业务包
- 事件出口是一个回调，引擎不知道谁在听、听到做什么
- 业务自定义消息原样存、原样发，只在转成模型输入那一步由业务翻译

照这个形状画，引擎只收五样：

- 模型调用。stream 函数与模型配置
- 消息转换。内部消息到模型输入的翻译，业务自定义的角色在这里处理
- 工具。执行接口与 schema，引擎不认识具体工具
- 事件回调。引擎发事件，不认识监听者
- 上下文变换。可选钩子，压缩挂在这里

不进引擎的两样：

- 权限。它是业务挂在工具调用前的钩子，拒绝即阻断。Clearance 类型门照样有效：工具本体只能从执行门进，与引擎认不认识会话无关
- 账本。引擎不写盘，业务监听消息结束事件落盘，这个监听是 await 屏障

钩子用链式包装：存上一个、调上一个、合并结果。扩展、会话、产品三层各自叠加互不覆盖。

两个事件要分开：本轮结束，与全部善后完成。我们现在混在一起。

不抄的两条：

- 上帝类。4348 行把持久化、压缩、重试、扩展、工具注册塞在一处，靠六个 install 方法叠加，读不出顺序依赖。我们拆成模块挂到会话上
- 事件无序号。它靠对象引用把消息和会话条目对回去，indexOf 兜底。我们的 epoch 加 seq 更强，别退回去

## 十、接口形状（草案）

五条接口都定义在引擎侧（wem-agent/src/agent/runtime/），业务在 sessions/ 实现，装配时交进去。引擎源码里不许出现 sessions:: 的引用。

一，模型调用。

`ust pub(crate) trait ModelStream {     async fn stream(&self, input: StepInput) -> Result<ModelOutput, ProviderError>; }`

现在由
untime::agent::AgentRuntime 直接持有 ModelRegistry 实现。改法：AgentRuntime 实现这个 trait，循环只收 Arc<dyn ModelStream></dyn>。备选切换、重试、流内恢复留在实现里，循环不认识。

二，消息转换。

`ust pub(crate) trait ContextProject {     fn to_provider_messages(&self, view: &ContextView) -> Vec<ProviderMessage>; }`

现在散在 context/assembly/composer.rs 与 metering/validate.rs。改法：合成一个实现，循环在每次调模型前调它。业务自定义的角色（子 agent 汇报、系统提示）在这里翻译，引擎不认识这些角色。

三，工具执行。

`ust pub(crate) trait ToolRunner {     async fn run(&self, calls: Vec<PendingToolCall>, session: SessionId) -> Vec<ToolCallOutcome>; }`

现在循环直接调 execute_tools，而它认识 AgentToolSet、Clearance、ToolContext。改法：	ool_gate 实现这个 trait，循环只收 Arc<dyn ToolRunner></dyn>。权限门仍在实现里，循环拿不到工具本体。

四，事件出口。

`ust pub(crate) trait EventSink {     fn emit(&self, update: AgentUpdate); }`

现在循环直接 event_tx.send。改法：收一个 sink，AgentEventStream 实现它。序号、环形缓冲、续传水位全在实现里，循环只管发。

五，上下文变换（可选）。

`ust pub(crate) trait ContextTransform {     fn transform(&self, view: &mut ContextView) -> Option<CompactionNotice>; }`

现在压缩判据在 context::compaction::decide，循环每步调它。改法：ContextManager 实现这个 trait，循环在装配后调一次。不传就不压（headless 场景用得上）。

不进引擎的两样怎么挂：

- 权限。ToolRunner 的实现里过 PermissionEngine，拿 Clearance 才构造 ToolContext。循环既不认识引擎也不认识凭据
- 账本。EventSink 的实现里监听 AgentUpdate::StepProgress 与 LoopEnd，由 sessions 落盘。引擎不写盘

装配点在 sessions/session_deps.rs：把五个 Arc<dyn ...> 组装好交给循环。wem run 这条 headless 路径给一组更瘦的实现（不落盘、不压缩、工具只读）。

动的顺序：

1. 先抽 EventSink，最薄，纯搬家
2. 再抽 ModelStream，把备选切换与重试留在实现里
3. 抽 ToolRunner，这一刀最值钱，循环从此拿不到工具本体
4. 抽 ContextProject 与 ContextTransform
5. 第二个消费方（headless）出现时再拆 crate

每步行为零变化，cargo test -p wem-agent 一条不改全过。

## 十一、示意图

现状：循环直接伸手拿业务的东西。

```mermaid
graph LR
    L[loop_runner] -->|取输入| Q[session 队列]
    L -->|判权限| P[PermissionEngine]
    L -->|写账本| R[session_repo]
    L -->|发事件| T[event_tx]
    L -->|调工具| G[tool_gate]
    L -->|压缩| D[compaction::decide]
```

目标：循环只认五个接口，业务在会话层实现后交进来。

```mermaid
graph LR
    subgraph 引擎
        L[loop_runner]
        M[ModelStream]
        C[ContextProject]
        R[ToolRunner]
        E[EventSink]
        X[ContextTransform]
        L --> M
        L --> C
        L --> R
        L --> E
        L --> X
    end
    subgraph 业务
        S[sessions]
        PE[PermissionEngine]
        RE[session_repo]
        ES[AgentEventStream]
    end
    S -.实现.-> M
    S -.实现.-> C
    G[tool_gate] -.实现.-> R
    PE -.挂在实现里.-> G
    S -.实现.-> X
    ES -.实现.-> E
    S -.挂在实现里.-> RE
```

装配：档决定参数，会话层组装五个实现交给循环。

```mermaid
graph TD
    F[wem.json 的 profile 段] --> V[启动时校验]
    V --> A[AgentConfig]
    A --> D[sessions/session_deps 装配]
    D -->|Arc dyn ModelStream| L
    D -->|Arc dyn ContextProject| L
    D -->|Arc dyn ToolRunner| L
    D -->|Arc dyn EventSink| L
    D -->|Arc dyn ContextTransform| L
    L[loop_runner]
```

headless 是第二个消费方：同一套接口，更瘦的实现。

```mermaid
graph LR
    H[wem run] -->|不落盘 不压缩 只读工具| L
    L[loop_runner]
```
