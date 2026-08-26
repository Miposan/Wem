# 协议层设计（wem-protocol）

> 状态：定稿。2026-08-22 首次成文，同日重写为完整版。
> 本文档是协议层的实施蓝图；实现与文档冲突时，要么改实现要么改文档并注明原因。

## 这层是什么，为什么独立成 crate

wem-protocol 是客户端和服务端之间的契约：纯数据类型加少量编解码，约 2000 行。wem-daemon 和 wem-tui 都依赖它，但两个客户端方向不依赖内核——wem-tui 的 [dependencies] 里没有 wem-core（dev-dependencies 里有，测试替身 MemoryDaemon 用）。

这条规矩的来源：客户端的代码（TUI、未来的移动端、第三方）只需要知道「怎么和内核对话」。协议独立成 crate 后，改内核不碰客户端编译；改协议，两端同时出编译错误——错误在编译期出现好过运行期的行为漂移。参考对象是 Codex 的 app-server-protocol（Pi 同构，见 pi 笔记第 6 节的依赖图对照）。

**「纯数据」的唯一例外**是 config.rs 的读写函数：配置文件解析逻辑复杂（查找链、环境变量覆盖、快照提交），两端都要用，放协议层比复制一份强。

## 消息模型：从一条消息的一生说起

协议的核心是 message.rs 的 Message（角色 + 内容块列表）。看一条消息的完整旅程，顺便把规矩过一遍：

你在 TUI 输入「修一下测试」。这变成一条 user 消息（Role::User，一个 Text 块），经 chat_room.send 落进事件流。loop 组装上下文时把它和历史一起交给 provider client，client 投影成各家协议的格式（Chat 的 messages 数组、Anthropic 的 user turn）。模型回复是 assistant 消息，可能带三种块：Thinking（思考链）、Text（正文）、ToolUse（工具调用，带 id）。工具结果回来是 user 消息带 ToolResult 块（tool_use_id 指回调用）。

这个模型上立着三条跨协议规矩（头注释是权威说明，这里讲为什么）：

**ToolUse 和 ToolResult 必须配对。** Anthropic 端点严格执行：assistant 的每个 tool_use 必须在下一条 user 消息里有同 id 的 tool_result，孤儿任何一边直接 400（deepseek 的 anthropic 端点同样严格——实测踩过）。守这条不变量的防线有三道，各守一段：

- 正常路径（loop_runner）：工具批次执行完，按调用顺序回填——并发执行返回完成序，必须 reorder
- 中断路径（loop_runner）：用户 Ctrl+C 时 assistant 可能已带 ToolUse 落盘，loop 补「已取消」的 ToolResult
- 组装出口（context/validate.rs 的 ensure_tool_pairing）：前两道之外的漏网（历史遗留的坏数据、未来新路径的 bug）在组装发送视图时兜底——孤儿 ToolUse 从发送视图移除，不伪造结果，历史本身不改

三道的分工哲学：前两道保证数据源头干净（落库的历史是对的），第三道保证无论历史怎么样，发出去的请求合法。改写历史的路径都要过这三关（压缩的 boundary 也只落在配对完整边界）。

**Thinking 只在 assistant 消息里，回传有各协议的规矩。** deepseek/glm 的思考链经 Chat 协议的 reasoning_content 往返；Anthropic 用 thinking 块。哪些轮次的 thinking 要回传（工具轮必须带，否则模型看不到自己上一步的推理）、怎么投影，规矩在 message.rs 头注释，三个 client 各自遵守。

**Image 存路径不存字节。** 内部模型里图片是路径引用；物化（读文件、base64）发生在投影时，带 mtime 缓存（历史里的图每轮请求全量重发，不缓存每轮都是磁盘 IO 加 MB 级编码）。vision: false 的模型收到图片降级成文字占位——发图必 400，降级是唯一可行解。

## 事件流：daemon 说什么，客户端听什么

daemon 通过 WS 推 AgentEvent（包一层 AgentEventNotification 带上 chat_room_id，客户端按当前观察的房间过滤）。事件目录（event.rs）：

| 类别 | 事件 | 消费者 |
|---|---|---|
| 流式 | TextDelta、Thinking | 聊天区实时渲染 |
| 工具 | ToolCallBegin、ToolCallEnd、StepProgress | 工具卡状态 |
| 状态 | PhaseChanged、Usage | header 的 ctx%、footer 的 working N/M |
| 交互 | PermissionRequired、SystemNotice | 审批浮层、提示条 |
| 边界 | TurnEnd、RunSettled、Error | UI 恢复输入态；hook（未来） |

**TurnEnd 和 RunSettled 的区分**（2026-08-22 拆分，此前只有一个 Done）：TurnEnd 在每个工具批次完成时发——一次模型调用加工具执行结束，但自动压缩、未来的排队消息都可能让 loop 再转起来。RunSettled 只在一切真正结束后发。UI 恢复「可输入」用 RunSettled；TurnEnd 是留给 hook 系统的 turn 边界信号。这个区分照搬 Pi 的 agent_end / agent_settled——它多做了两年，这个坑它先踩过。

## RPC：jsonrpc.rs

传输是 WS 上的 JSON-RPC 2.0。编解码单一实现在 jsonrpc.rs（2026-08-22 下沉到协议层，此前 daemon 和 TUI 各拼各的 JSON）：

- Request（带 id，必须应答）、Response（result/error 互斥，serde skip 掉空侧）、Notification（无 id，事件推送）
- parse_frame 把文本帧解析成三种形态之一，不符合形状返回 None（调用方回 PARSE_ERROR）
- 错误码：JSON-RPC 标准码（-32700/-32602/-32603）加三个 wem 扩展——-32001 资源不存在、-32002 版本冲突、-32003 循环引用

**PROTOCOL_VERSION**（当前 1）：手维护的语义版本，标识协议结构。和 GIT_VERSION（build.rs 编译期生成的 git 哈希，标识构建）配合：git 版本不一致说明 daemon 是没重启的旧构建，协议版本不一致说明两端协议结构对不上——后者是发布后客户端和 daemon 各版本漂移时的判断依据（桌面端复杂化后的真问题，最小答案就是一个常量，Pi 同款）。

**命名空间目录**：chat_rooms.*（房间生命周期）、chat_room.*（房间内操作）、agent.*（模型/统计/配置）、settings.*（用户设置 KV）、documents.* / blocks.*（知识库）、projects.list、server.info。method 字符串路由在 daemon 的 handler，但每个 method 的参数类型定义在协议层（客户端调用有类型检查）。

## 配置契约：一次表单保存的往返

场景：你在 /config 改了 API key 按保存。链路上的规矩：

**读出打码。** agent.config.read 返回的 api_key 是 *** 加尾四位——原文不出 daemon。为什么在服务边界打码而不是不返回：表单需要显示「已设置」的状态（尾四位让人认出是哪个 key）。

**写回还原。** 表单把打码值原样传回表示「没改」；daemon 按 provider id 匹配旧配置还原成真值。空串表示清除（改用环境变量），其他值是新的 key。is_masked_key 是判断的单一来源（wem-protocol 的 config.rs，常量 MASKED_KEY_PREFIX）——这个判断散在 daemon 和 TUI 四处时曾各写各的，统一后改前缀只动一处。

**写是合并语义。** agent.config.write 只覆盖表单管的字段（providers、default_model、max_tokens），wem.json 里手写的 hooks、mcp_servers 原样保留——配置文件是人的资产，表单只改它管的。写入原子操作（临时文件加 rename），成功后 daemon 主动热重载（当场报配置错误，不用等 watcher 防抖）。

## 上下文策略与窗口默认值

context.rs 的 ContextPolicy（压缩阈值 0.85、保留尾部 4 条、环境层开关、记忆检索预留）三级配置：wem.json [agent].context_policy 全局 < AgentConfig.context_policy 每 agent < 代码默认值。DEFAULT_MAX_CONTEXT_TOKENS（200k）也在这——它是模型未声明 ctx 时的兜底，模型条目的声明优先（每轮解析，见 provider.md）。

窗口常量放协议层的原因：daemon（loop 解析）、TUI（header 初始显示）都用，放 core 会让 TUI 依赖内核。

## 模块清单

| 模块 | 内容 | 一句话 |
|---|---|---|
| message | Message/Role/ContentBlock | 消息模型与投影规矩（头注释是权威） |
| event | AgentEvent 目录、Phase、SessionState | 事件流 |
| jsonrpc | RPC 编解码、错误码、PROTOCOL_VERSION | 两端共享的传输层 |
| config | Config 类型、读写、打码契约、快照提交 | 配置文件契约 |
| provider | ProviderInfo/ModelInfo/WireApi、normalize_model | 模型端点声明 |
| chat_room | AgentConfig、CreateChatRoomRequest、ChatRoomSummary | 会话契约 |
| context | ContextPolicy、窗口默认值 | 策略参数 |
| permission | 规则类型、四态决策 | 权限契约 |
| knowledge | Block/Document | 知识库契约 |
| paths / auth / project | 数据路径、token、项目锚定（含 git_status） | 三端共用计算 |
| injection / hooks / stats | 注入片段、hook 配置、统计 | 辅助契约 |
