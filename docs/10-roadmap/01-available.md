# 第一批「可用」

> 状态：已完成（2026-10-02 当日实施并验证）。
> 读完这篇你能回答：**第一批「可用」要解决哪三类问题？13 项（1.1–1.13）各自原来是什么样、改成什么样、落在哪些文件、怎么验收？哪一项被撤销了、哪两处最终做法和初稿不一样，为什么？**
> 这是路线图三批里的第一批。三批怎么划分、从哪读起，见 [README.md](README.md)。

## 这一批要解决什么

日常拿 Wem 改代码的时候，让人不敢真正把它用起来的不是「功能不够多」，而是三类事：

1. **最不该断的地方断了。** 模型请求撞上上下文超限、流式输出中途出错、进程里某个工具崩掉、想中断一个正在跑的工具——这些情况原来都没有兜底，会话会一直挂在「运行中」，或者已经产出的内容直接丢掉。
2. **它不知道项目的规矩。** 项目里写好的「用什么命令跑测试」「哪些东西别动」这类约定它一个字都读不到；它也不会在动手前把打算讲清楚、不确定的时候先问一句。
3. **跑起来插不上话。** 它正干活的时候你想补一个条件，消息发不进去；或者排队只能存一条，后一条把前一条悄悄覆盖掉。

这一批就按这三块来补：1.1–1.4 是「请求与执行可靠性」，1.5–1.11 是「行为框架与上下文注入」，1.12–1.13 是「协作与守卫」。设计稿分散在几篇文档里：[06-resilience.md](../04-agent-loop/06-resilience.md)（1.1–1.4）、[07-behavior.md](../04-agent-loop/07-behavior.md)（1.5–1.10）、[08-edit-trust.md](../04-agent-loop/08-edit-trust.md)（1.13）、[02-architecture.md](../04-agent-loop/02-architecture.md) 末节（1.12）；1.11 是一次小修，不需要单独的设计文档。

下面每一项都按四件事写：**现状**（原来是什么样）、**动作**（改成什么样）、**落点**（改在哪些文件）、**验收**（怎么证明改对了）。

## 一、请求与执行可靠性（1.1–1.4）

这一块要解决的总体问题：模型调用和工具执行的每一条失败路径都得有人兜底——会话不能悬挂、已经产出的内容不能丢、想中断的时候必须能及时中断。设计见 [06-resilience.md](../04-agent-loop/06-resilience.md)。

### 1.1 超窗兜底

**现状。** 会被重试的错误只有网络错误、限流（RateLimited）和 5xx 三类，`is_retryable` 不认 400 这类请求错误，撞上就直接失败（provider/types.rs:102-112）。流式请求如果撞上 context-length 错误（也就是「上下文超长」，超出了模型的窗口），整轮对话立刻走 `fail_session` 结束（loop_runner.rs:296-303）。压缩目前也只有一道主动防线——用量到窗口 0.85 的 hard 线；万一 token 估算本身漂了，或者单条消息大到一下击穿窗口，就没有第二道防线了。

**动作。** 认出「上下文超长」这一类错误（按错误 message 里的关键词和状态码组合来判断，三家协议各自的特征写进 provider 层）→ 把本地那份估算账填满到窗口上限（防止同一条请求被反复重发）→ 就地触发一次同步压缩 → 重发一次；还是失败才结束本轮。

**落点。** provider/types.rs（错误分类新增一个变体）、loop_runner.rs（`stream_model_response` 的错误分支）、context（复用 hard 线那个同步压缩入口）。

**验收。** mock provider 第一次返回超长的 400、压缩后重发返回成功——断言压缩确实被调用、请求恰好重发一次、事件流里没有重复消息；错误分类的单测覆盖三家协议的错误文案。

### 1.2 断流重试与部分产出保全

**现状。** 重试只包在「流建立」那一段（loop_runner.rs:559-571）；流内出错会直接映射成 `StreamError` 结束整轮，已经广播出去的增量文本不落盘（:589-591）——表现就是用户屏幕上打了一半的字，重启之后历史里没有。

**动作。** 分两种情况处理。**尚无任何增量**时，按可重试错误重试，对用户无感；**已有增量**时，把已产出的文本连同「被中断」这个状态一起落成一条 assistant 消息（先把内容保住），轮次以一个可恢复的错误结束，用户说一句「继续」就能接着走。只有重试耗尽、或者碰上不可重试的错误，才走现有的失败路径。`retry_after_ms` 用来做退避等待，另外补上 jitter（抖动，避免多个请求卡在同一时刻一起重试）。

**落点。** loop_runner.rs 的流循环、provider/retry.rs。

**验收。** mock 流在第 N 个事件之后注入 Err——无增量的场景自动重试并完成；有增量的场景消息落盘（内容等于已收到的增量）、会话回到 Idle、再次发送正常。

### 1.3 panic 隔离

**现状。** `AgentRuntime::run` 的 spawn 里直接 await 循环（runtime/agent.rs:189-203），工具或循环一旦 panic 不会产生任何事件，会话就一直滞留在 Running，客户端只能靠 8 秒 / 15 秒的超时兜底。

**动作。** 执行任务外面包一层 `catch_unwind`（配 AssertUnwindSafe）——把 panic 转成 `LoopEnd(Failed)` 加 `RunSettled` 加一条错误事件，事件流里补上配对；工具执行层同样兜住单个工具的 panic，转成 `ToolResult::error`（一个工具崩掉不拖垮整批）。

**落点。** runtime/agent.rs、runtime/tool_executor.rs。

**验收。** 注入 panic 的工具和循环各一例——会话回到 Idle、客户端收到错误事件、该轮的 tool_use 都有配对结果。

### 1.4 工具取消盲区

**现状。** 只有 shell_exec 会在命令里 select 取消并杀掉进程树；MCP、文件类工具不检查 cancel；`execute_tools` 的批量 await 没有外层取消检查（tool_executor.rs:147-188）——于是中断一次 MCP 调用只能干等着它返回。

**动作。** 批量执行外面加一层 `select!(cancel)`：取消到达时停止等待剩余工具，为每个没跑完的调用落一条「已取消」结果（守住配对不变量），后台任务按它的种类走既有的停止入口（`TaskRegistry` 的 stop）。工具内部本来就能响应取消的（shell 已有）继续各自优化。

**落点。** tool_executor.rs、loop_runner.rs（取消路径）。

**验收。** mock 慢工具加取消——当轮在取消后一个 tick 量级内结束、所有 tool_use 配对完整、会话回 Idle。

## 二、行为框架与上下文注入（1.5–1.11）

这一块要解决的总体问题：让模型**先有规矩、再有背景**——规矩是它怎么计划、怎么报进度、怎么验证、怎么收尾；背景是这个项目是什么、用什么命令。另外请求的前缀要稳定下来，能被缓存住。设计见 [07-behavior.md](../04-agent-loop/07-behavior.md)。

### 1.5 项目说明书加载

**现状。** AGENTS.md / CLAUDE.md 从来不进上下文——全库没有任何读取点（在 core / daemon / protocol 里复核过，零命中）；TUI 的 `/init` 会让模型生成一份 AGENTS.md，可生成之后没有任何代码去读它。

**动作。** 组装管线新增一层「项目说明」：从工作目录向上到项目根收集 `AGENTS.md`（兼容 `CLAUDE.md`、`.wem/AGENTS.md`，同名时取更深的那份），再加上用户级的 `~/.wem/AGENTS.md`；按总字节上限截断；注入到 system 静态段尾部（不污染前缀缓存的稳定区）。

**落点。** context 域（新增 project_doc 装载器，加上 system 组装这边的接线）。

**验收。** 项目里放一份写明「测试跑 cargo test -p wem-core」的 AGENTS.md——新会话首轮的 system 里包含这段内容；层级合并顺序（深覆盖浅）有单测。

### 1.6 行为框架（提示词重写）

**现状。** 行为规则一共 7 条（prompt.rs:62-71），其中第 4 条「be brief… 不解释做了什么」与「长任务要报进度」直接冲突；验证、歧义处理、最终答复格式这些跨任务的指导一条都没有。

**动作。** 把规则段重写成分节的行为准则——Progress（长任务中间报进度）、Ambiguity（不确定就问）、Verification（改完自检）、Final answer（收尾结构，以及 file:line 引用格式）；子 agent 拿一份精简版（读之前先写、最小改动、破坏性操作先说明）。

**落点。** context/prompt.rs、context/system.rs。

**验收。** 新会话里让模型做一次跨 5 个文件的小重构——观察它过程中有进度、改完跑验证、答复里带可点击的 file:line。

### 1.7 计划工具（已撤销）

**初稿。** 新增一个 `update_plan` 工具（入参 plan: [{step, status}]，至多一个 in_progress），状态存在 AgentRuntime 里、同时落一条 SessionEvent，三端渲染成步骤条。

**撤销理由。** 界面只给出「计划 2/5」这样的计数，看不到计划本身，「给用户看进度」这件事并没有兑现；计划只活在单次 tool call 的历史里、不会被重新注入；而且它与工具卡流（「正在干嘛」的真信号）信息高度重叠。多步任务的计划直接在回复里讲就行。详见 [07-behavior.md](../04-agent-loop/07-behavior.md) 的「明确不做」一节——实现和事件变体一并移除。

### 1.8 验证闭环

**现状。** 规则里没有一条要求改完自检；PostToolUse hook 的返回值被丢掉（tool_executor.rs:265-269）——于是「改完自动跑 cargo check」这类配置根本接不上。

**动作。** 两件事一起做：一是把验证要求写进行为准则（见 1.6）；二是把 PostToolUse 的 hook 输出（exit code 2 / stdout 里的 JSON）作为附加的 tool_result 回灌给模型，让「编辑后自动检查」有地方落。项目自带的检查命令（AGENTS.md 里的约定）供模型选择，不新增专用工具。

**落点。** tool_executor.rs（PostToolUse 回灌）、hooks 协议（完整版配合 3.5 的事件集扩展做，本批先落「回灌」这一半）。

**验收。** 配一个 PostToolUse hook（apply_patch 之后跑检查）——检查输出出现在下一轮模型可读的 tool_result 里，模型依据它修正错误。

### 1.9 结构化提问工具

**现状。** 需求有歧义时模型只有两条路——按自己猜的做（猜错就整轮重来），或者把问题写进最终回复里（用户答完还得重新交代一遍上下文）。全库没有 request_user_input / AskUserQuestion 这一类工具。

**动作。** 新增 `ask_user` 工具（questions: [{header, question, options:[{label, description}]}]）；复用审批那条等待通道（跟 PermissionRequired 同款：事件 → 客户端浮层 → oneshot 回执）；TUI / Web / VSCode 三端把选项呈现出来供用户点选。

**落点。** tools/（新工具）、tool_executor（复用等待通道）、protocol/event.rs（事件变体）、三端 UI。

**验收。** 让模型处理一个含糊的需求——它调用 ask_user、TUI 出现可选项、选完之后模型继续做且行为符合所选。

### 1.10 请求前缀修复（缓存与成本）

**现状。** system 每一步都重建（pipeline.rs:106），而身份段里带着秒级时间戳、又排在 system 的最前面（prompt.rs:16）——两家的自动前缀缓存一次都命中不了；客户端也不发任何显式的缓存标记。结果是长会话每一步都全价重算，越跑越慢越贵，省 token 的压力全压到了有损压缩身上。

**动作。** 把时间戳移出 system 静态段（改由 current_time 工具，或者每轮一条不参与缓存的提醒消息来承担）；Anthropic 客户端加 cache_control（在 system、tools、最后一条 user 消息这三处打断点），Chat / Responses 客户端保持前缀字节稳定（做完时间戳这件事之后自然成立）。

**落点。** context/prompt.rs、context/system.rs、provider 三家客户端。

**验收。** 单测断言「连续两次 assemble 出来的 system 字符串逐字节相等」；Anthropic 的请求体里带缓存断点字段。

### 1.11 IDE 上下文注入修复

**现状。** 环境快照里有 `ide_context` 字段（environment.rs:23、:39 从 user_context 拷进来），但 `initial_section` 与 `update_section` 两处渲染都不输出它（只输出工作目录 / git / 模式）；`wem-protocol/src/injection.rs` 里 `<wem_context source="ide">` 的渲染函数写好了，却没有任何调用点。采集链路（TUI 的 fetch_ide_context → `session.update_context` RPC → UserContext）整条都是通的，只在最后一步断掉——用户在编辑器里选了一段代码，模型看不到。

**动作。** 在两处 section 接上 ide_context 渲染（复用或对齐 injection.rs 既有的形状）；初始快照进 system，之后的变化走环境更新注入（按环境注入区既有的规则，不落流）。

**落点。** context/environment.rs。

**验收。** 在 TUI 里（装了 Codex 扩展，或者经 WEM_IDE_IPC_PATH 注入测试路径）发一条消息——组装出的上下文里含当前文件、光标、选区；没有编辑器上下文时这一段整体省略、不报错。

## 三、协作与守卫（1.12–1.13）

这一块要解决的总体问题：agent 在干活的过程中你能插得进话、排得住队，以及改文件的每条路径都得守着同一套规矩。

### 1.12 运行中 steer 与排队

**现状。** 忙的时候 `session.send` 直接返回 SessionBusy；TUI 的排队是客户端单槽，后一条覆盖前一条；Web 端忙的时候根本发不进去。设计（投递模式、排空点、abort 语义、崩溃重投）已经在 [02-architecture.md](../04-agent-loop/02-architecture.md) 末节定稿，里面有实施拆解和测试清单。

**动作。** 照那份设计实施——session.send 加 delivery 参数（steer / followUp 两种投递模式）；runtime 两条 FIFO 队列加上 InputQueued / InputClaimed 事件；loop_runner 两个排空点；TUI 删掉本地单槽；Web 端加排队提示。

**落点。** 按设计文档里的实施拆解执行。

**验收。** 按设计文档的测试清单（入队、排空、abort 清理、崩溃重投这四条事件流断言）加手动端到端。

### 1.13 file_write 守卫对齐

**现状。** 写文件（file_write）是唯一绕过 mtime 守卫的编辑路径——不要求先读过、不检查是否写到工作目录之外、不回 diff；用整文件重写的方式改文件时，用户并发的手改会无声无息地消失。

**动作。** file_write 跟 apply_patch 走同一套守卫（读过校验、目录包含性检查、落盘后回 diff）；三处路径检查抽成一个共享函数，不留第三份实现。快照能力（撤销要用）随 [08-edit-trust.md](../04-agent-loop/08-edit-trust.md) 同批设计，这一项先落守卫。

**落点。** tools/file_ops.rs、tools/apply_patch.rs（抽共享）。

**验收。** 对没读过的既有文件调用 file_write 被拒并提示先读；往工作目录之外写入被拒；成功写入的结果里带 diff。

## 与其他批的关系

- 1.12（steer）落地之后，VSCode 插件端（2.2）的输入行为可以直接对齐 steer 语义，不需要第二次改协议。
- 1.13 与 2.3（撤销快照）共用同一条守卫路径，实施时一次做全。
- 1.11（IDE 上下文注入）是 VSCode 端编辑器集成（2.2）在 daemon 侧的前置条件。
- 1.6 定的最终答复格式（file:line）是 VSCode 端能做成可点击引用的前提。

## 实施完成情况（2026-10-02）

12 项落地、1 项撤销（1.7 计划工具，理由见上）。验证结果：`cargo clippy --workspace --all-targets` 0 警告，`cargo test --workspace` 全通过（新增覆盖：超窗错误分类、退避抖动、file_write 守卫三态、Anthropic 缓存断点、system 前缀逐字节稳定、提问选项校验与回执、排队入队 / abort 清理 / claim 按序 / 重投对账）。

与初稿有两处出入（都已经同步进设计文档的实施注记里）：

1. **1.10 的 prompt_cache_key 暂缓。** 它需要在 Provider 接口上加一条会话标识的传递链，而收益只限于缓存路由的优化——正文时间戳移除加上 Anthropic 断点已经拿到了主要收益，这个 key 等真出现命中率问题了再补（[07-behavior.md](../04-agent-loop/07-behavior.md) 设计五）。
2. **1.13 的路径策略反向统一。** 初稿说的是「file_write 对齐 apply_patch 的工作目录约束」，实施时改成去掉 apply_patch 的硬约束——全局助手用绝对路径改项目文件是核心场景，这种硬边界在业界同型工具里也不存在，真正的边界是权限与危险路径检查（[08-edit-trust.md](../04-agent-loop/08-edit-trust.md) 设计一）。

其余关键落点：协议层有 DeliveryMode 与 InputQueued / InputClaimed（带条目 id，是后续对账与重投的凭据）；TaskRegistry 没有动；TUI 新增提问浮层（WaitingQuestion 态）；VSCode / Web 端不在本批（VSCode 排在第二批，Web 没有改动——它忙时发送天然吃缺省的 followUp）。

---

**本篇是路线图的第一批。** **下一篇** [02-usable.md](02-usable.md) 讲第二批「好用」：终端界面补细节、VSCode 端立起来、改动可撤销可审查、图片能发进对话。三批的划分和入口见 [README.md](README.md)。
