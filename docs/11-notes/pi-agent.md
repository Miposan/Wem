# Pi Agent 学习笔记

> 状态：笔记（调研稿）。源码在 `temp/pi-agent`。
> 读完这篇你能回答：**Pi 这个参考项目在同一个问题上做对了哪几件事？Wem 现在差在哪一步、补起来要动什么、值不值得学？**
> 这篇按「场景 → Pi 怎么做 → 我们差在哪 → 要不要学」组织，每节自包含，不要求先读源码。

## Pi 是什么

Pi（badlogic/pi-mono，作者 Mario Zechner）是一个 TypeScript 写的 agent 全家桶，分成若干个包：protocol（协议）、server（服务）、agent（运行时）、ai（模型调用）、coding-agent（终端客户端）。它的分层和 Wem 一一对应（wem-protocol / wem-daemon /wem-core / wem-tui），体量也接近，所以它的设计对我们参考价值直接——**同样的问题，它多做了两年**。

下面每节从一个实际场景开始。

## 1. agent 跑到一半，你又想到一句话

**场景。** 模型正在干活，你发现说漏了一个条件，现在想补一句「别动测试文件」。

**Wem 现在的行为**：发不进去。服务端在回复进行中直接拒绝（SessionBusy），TUI 客户端自己做了个补偿——消息存到本地一个槽里，等回复结束自动发出。这有两个问题：排队只发生在 TUI，Web 端没有；排在本地，等回复结束时才进服务端，中间没有「正在处理你刚说的话」的反馈。

**Pi 的行为**：发消息时带一个投递模式参数，三种：

- `steer`：打断当前输出，把这句话注入到下一次模型调用前——模型下一轮就知道「别动测试文件」，不用等整个任务跑完
- `followUp`：排在后面，agent 这轮干完活自动接着处理
- `nextTurn`：下个 loop 开始时注入（和 steer 的区别在时机粒度）

**背后的实现**（agent-loop.ts）值得单独说，因为它决定了这个能力好不好移植。Pi 的主循环是两层 while：

- 内层处理 loop：每个 loop 开始前，问一次「有没有排队的 steer 消息」，有就先塞进上下文再调模型
- 外层处理续跑：模型说完了、没有工具要执行、本来该结束的时候，问一次「有没有 followUp 消息」，有就当作新输入继续跑

关键设计：这两个「问一次」在 Pi 里不是 loop 自己的队列，是外部注入的回调（`getSteeringMessages()` / `getFollowUpMessages()`）。loop 只约定排空的时机，不管消息从哪来、怎么存。所以会话层、扩展系统、远程客户端都可以往里塞消息，loop 一行不用改。

**我们怎么学**：把 steer 语义做进服务端。session.send 在 Running 时不再拒绝，改为按投递模式入服务端队列；loop_runner 在 loop 间隙排空。之后 TUI 的客户端排队删掉，Web 端白得这个能力，三端行为一致。这是协议加字段 + loop 加排空点的中等改动。

## 2. 「回复结束」其实是两件事

**场景。** 对话很长，模型说完一段，上下文快满了，自动压缩触发。压缩本身又是一次模型调用——从 UI 的视角看，「这次回复」到底结束了没有？

**Wem 现在的行为**：Done 事件只在真正结束时发（压缩后续跑，loop 不退出）。语义上是对的，但事件流里只有一个「Done」，分不出「单次模型输出结束」和「一切尘埃落定」。

**Pi 的行为**：拆成两个事件。

- `agent_end`：一次 agent 运行结束（一次用户提交对应的完整处理完）
- `agent_settled`：在这之后，自动重试、自动压缩、排队续跑都不会再发生

UI 恢复「可输入」状态用 settled 才对；而 hook/扩展可能需要 agent_end 这个更早的时机（比如每次运行完做一次记录，不管后面还续不续）。

**我们怎么学**：AgentEvent 拆出 LoopEnd 和 RunSettled 两个变体，语义对齐这两个词。改动小，但要在做 hook 系统之前拆——事件是 hook 的地基，地基的语义先立住。

## 3. 压缩之后，模型还记得什么

**场景。** 长对话压缩，早期讨论被摘成一段话。摘要质量差的话，模型忘了自己做过什么决定、改过哪些文件，开始重复劳动。

**Wem 现在的行为**：摘要 prompt 是一句话——"Summarize the following conversation in a concise paragraph"。产出一段自然语言，模型自己决定写什么。

**Pi 的行为**，两个点：

第一，摘要 prompt 是固定格式的 checkpoint，明确写着「给下一个接手的 LLM 用」：

```
## Goal                 用户想干什么
## Constraints          用户提过的约束和偏好
## Progress             Done / In Progress / Blocked 三档
## Key Decisions        做了什么决定、为什么
## Next Steps           接下来按顺序做什么
## Critical Context     继续干活必需的数据、路径、报错原文
```

最后一行要求「保留精确的文件路径、函数名、错误信息」。格式固定意味着每次压缩产出可预期，不会因为模型心情丢掉关键信息。

第二，二次压缩不从头再摘。已有一份 checkpoint 时，走另一套更新规则（UPDATE_INSTRUCTIONS）：把新进展并进原结构，老的不丢。

第三（这个最容易被忽略），每次压缩把本次涉及到的 readFiles / modifiedFiles 记进压缩条目，下次压缩从上一次的记录**继承累计**。多轮压缩后，文件操作史不丢——模型始终知道这个会话碰过哪些文件。

**我们怎么学**：换结构化 prompt 是纯 prompt 工程，当天能做；CompactBoundary 事件加 files 字段、压缩时累计继承，是事件结构的小改。两项都做，压缩质量会有肉眼可见的提升。

## 4. 长任务跑到一半想换模型

**场景。** 任务跑到第 20 轮，你发现这个模型不行，切到另一个。希望下一轮立刻用新模型，而不是等整个任务结束。

**Pi 的行为**：每个 loop 结束后有一个钩子 `prepareNextTurn`，可以返回替换——换上下文、换模型、换思考档位。中途切模型是内建能力，不是特殊路径。

**Wem 现状**：每轮路由解析已经支持（每轮从 registry 解析当前模型），差距只有一处：模型名取的是 loop 开始时的 config 快照，中途改配置要下一轮才吃到。把快照换成每 loop 重读就补齐了。

顺带一个 loop 间隙的细节：Pi 在输出因 token 上限被截断时（stopReason === "length"），该消息里的全部工具调用**主动判失败、不执行**——截断的参数可能是半截 JSON，执行结果不可预期。我们现在会让它带半截参数去执行，报错语义模糊。补一个判断的事。

## 5. 更远处的三样（记录在案，暂不动手）

**模型目录内置。** Pi 的模型表是代码里生成的（models.generated.ts），contextWindow、报价、思考档位映射全在目录里，用户零配置。我们的 ctx/vision 靠用户手填（拉模型列表拿不到这些属性）。可以内置常用模型目录，用户配置只做覆盖。中等工作量。

**兼容差异显式化。** Pi 给 OpenAI 兼容端点的逐家怪癖（不回 usage、流式分块差异）做了显式的 compat 结构，按 baseUrl 自动取用。我们的怪癖散在各 client 的 if 分支里，理念相同但没有结构化。等下次被某家新怪癖坑的时候顺势收拢。

**会话树。** Pi 的会话文件是树：每条记录带 id/parentId，支持从任意历史节点分叉（fork）、跳回历史节点重写（navigateTree）、分支切换时留摘要。「回到十分钟前重新来」我们的线性事件流做不到。这是存储层重构，动一次伤筋动骨，值得但必须单独立项，不在功能迭代里顺手改。

另外它有一套代码级扩展系统（七类注册面 + 错误隔离），前一轮调研记过，见 git 历史或直接看源码 packages/coding-agent/src/core/extensions/。

## 6. 模块怎么切：依赖图、协议、错误

这节看它的仓库组织。先说结论：它把「通信只经过协议」执行得比我们彻底，协议层比我们多了三样东西，内核分了两层而我们是一层。

**依赖图。** 包之间的依赖是单向无环的：protocol 谁也不依赖；ai 只依赖 telemetry；agent 依赖 ai；server 和 client 都只依赖 protocol——server 不知道 client 的存在，反过来也一样，两边的连接管理、错误类型各自实现但形状对称。coding-agent 站在最上层，把 client、tui、agent 拼起来。

Wem 的差距在一处：daemon 的 ws 模块和 TUI 的 ws_client 各自手拼 JSON-RPC 消息（jsonrpc.rs 一份、ws_client 里隐式一份）。协议类型在 wem-protocol 没错，但「消息怎么编码、错误码怎么映射」两端各写各的。Pi 的做法是把编解码整体下沉进 protocol 包，两端只剩各自的 socket 管理。我们照做的话：wem-protocol 加 jsonrpc 模块（Request/Response/Notification + 错误码），daemon 和 tui 都调它。

**协议层多出来的三样。** 第一样是版本常量：PROTOCOL_VERSION = 1，写在 schema 文件第一行，握手时对。做桌面端版本漂移问题时的最小答案。第二样是 schema 严格校验：全部消息用 typebox 定义（StrictObject，additionalProperties: false，多一个字段直接拒），TS 类型从 schema 派生，单一事实源。Rust 这边 serde 结构体本身就近乎 schema，差距主要在「多字段容忍」——serde 默认忽略未知字段，为了前向兼容这是对的，但意味着没有「协议违约」的检测点。可以不动，知道差异就行。第三样是 CBOR + framing：二进制编码带帧，为的是多路复用和大消息切块。我们 JSON 一条线到底，个人工具不需要，不学。

**内核分两层。** agent 包里，agent-loop.ts 是一个 796 行的裸循环——无状态，只管「取消息→调模型→执行工具→排空队列」这个节拍；会话状态、持久化、恢复、压缩、遥测全部在旁边的 harness/ 目录，两层之间只靠回调和事件来往。

我们的 loop_runner.rs 是 712 行一层：循环、工具结果落库、取消补配对、phase 状态机都在一个文件里。之前审计时说过「值得拆但别急」，现在有了参照系：按 Pi 的切法，裸循环留在 loop_runner，工具结果持久化和 phase 推进挪出去成独立模块。等下次大动 loop 的时候照这个方向切。

**错误是结构化数据。** harness 的错误全部是 TaggedError：LaneBusy 带 lane 和 operationId，NothingToCompact 带说明，恢复时遇到的日志损坏有 13 种机器可读的分类（RecordLogCorruptionReason），程序能按错误类型做不同处理。

我们的 wem-core 里还有不少 Result<_, String>（start_chat_stream 好一点，是 thiserror 枚举）。字符串错误没法被调用方分支处理，只能给人看。方向：新增的错误一律类型化，改到旧代码时顺手换，不专门刷一遍。

这节的落地项：jsonrpc 下沉 wem-protocol（小）、PROTOCOL_VERSION（小）、loop 拆层（大，跟随下次 loop 改造）、错误类型化（渐进）。

## 建议的落地顺序

| # | 项 | 成本 | 依赖 |
|---|---|---|---|
| 1 | 结构化压缩摘要 + 文件操作史 | 小 | 无 |
| 2 | Done 拆 LoopEnd / RunSettled | 小 | 无，但要在 hook 之前 |
| 3 | 截断时 fail 全部 tool_call | 小 | 无 |
| 4 | 每轮重读模型配置 | 小 | 无 |
| 5 | 服务端 steer 队列 | 中 | 协议加投递模式字段 |
| 6 | 内置模型目录 | 中 | 无 |
| 7 | 会话树 | 大 | 单独立项 |
| 8 | jsonrpc 编解码下沉 wem-protocol | 小 | 无 |
| 9 | PROTOCOL_VERSION 握手 | 小 | 无 |

---

**上一篇** [multi-client-architecture.md](multi-client-architecture.md)（多端客户端架构调研）。**下一篇** [tui-visual-refinement.md](tui-visual-refinement.md)（TUI 视觉与信息架构打磨的设计记录）。这一组笔记的清单见 [docs/README.md](../README.md) 的「10 路线图 / 11 笔记」一节。
