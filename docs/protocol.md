# 协议层设计（wem-protocol）

> 状态：定稿。2026-08-22 首次成文。
> 本文档是协议层的实施蓝图；实现与本文冲突时，要么改实现要么改文档并注明原因。

## 这层是什么

wem-protocol 是客户端和服务端之间的契约：纯数据类型加少量编解码，零执行逻辑（唯一例外是 config 的读写函数，见「配置契约」节）。wem-daemon 和 wem-tui 都依赖它，但两个客户端 crate 互不依赖。这条规矩用 Cargo 依赖表达：wem-tui 的 [dependencies] 里没有 wem-core（只在 dev-dependencies 里，测试替身用）。

为什么值得一个独立 crate：客户端的代码（TUI、未来的移动端）只需要知道「怎么对话」，不需要链接整个内核。协议改了，两端同时看到编译错误；内核改了，客户端不用重编。

## 从一条消息说起

协议的核心是消息模型（message.rs）。一条消息有角色（System/User/Assistant）和内容块列表。内容块 ContentBlock 有五种，其中三种有跨协议的规矩：

**ToolUse 和 ToolResult 必须配对。** 模型发起的每个工具调用（ToolUse，带 id）必须紧跟一条 user 消息，里面有同 id 的 ToolResult。Anthropic 端点严格执行这条，孤儿任何一边都直接 400。守这条不变量的路径有三处，各有各的理由：

- 正常路径：loop_runner 执行完工具批次，按调用顺序回填结果（并发执行返回完成序，必须重排）
- 中断路径：用户 Ctrl+C 时 assistant 可能已带 ToolUse 落盘，loop 补一条「已取消」的 ToolResult
- 组装出口：validate.rs 的 ensure_tool_pairing 把漏网的孤儿 ToolUse 从发送视图移除——历史里真有配对断裂（比如更早的 bug 留下的），也不至于组装出 400 请求

**Thinking 只出现在 assistant 消息里，回传有规矩。** glm/deepseek 的思考链经 Chat 协议的 reasoning_content 字段往返；Anthropic 用 thinking 块。投影规则在 message.rs 头注释里，三个 provider client 各自遵守。

**Image 存路径不存字节。** 内部模型里图片是路径引用，物化（读文件、base64 编码）发生在各协议投影时，带缓存。声明了 vision: false 的模型收到图片时降级成文字占位，防止 400。

## 事件流

daemon 通过 WS 推送 AgentEvent（每条带 chat_room_id，客户端按当前观察的房间过滤）。事件目录（event.rs）：

- 流式：TextDelta、Thinking
- 工具：ToolCallBegin、ToolCallEnd、StepProgress
- 状态：PhaseChanged、Usage（token 用量和窗口占用，header 的 ctx% 数据源）
- 交互：PermissionRequired、SystemNotice（后台任务完成等）
- 边界：TurnEnd、RunSettled、Error

**TurnEnd 和 RunSettled 是两个时机，别混。** TurnEnd 在每个工具批次完成时发——一次模型调用加工具执行结束，但后面可能还有自动续跑（压缩、排队消息都会让 loop 再转起来）。RunSettled 只在一切尘埃落定后发一次：没有自动重试、没有压缩、没有排队。UI 恢复「可输入」状态用 RunSettled；TurnEnd 是给未来的 hook 系统留的 turn 边界信号。

这个区分来自 Pi 的 agent_end / agent_settled（调研记录见 pi-agent-design-notes.md 第 2 节）。

## RPC

传输是 WS 上的 JSON-RPC 2.0。编解码在 jsonrpc.rs（两端共享的单一实现）：Request（带 id）、Response（result/error 互斥）、Notification（无 id，事件推送用），加一个 parse_frame 把文本帧解析成三种形态之一。

**错误码**用 JSON-RPC 标准码（-32700 解析错误、-32602 参数错）加三个 wem 扩展：-32001 资源不存在、-32002 版本冲突、-32003 循环引用。

**PROTOCOL_VERSION 是语义版本**（当前 1），标识协议结构而非构建。git 哈希（GIT_VERSION，build.rs 编译期生成）标识构建。server.info 两个都返回，客户端连接时对比。

**命名空间目录**（method 前缀 → 职责）：

- chat_rooms.*：房间生命周期（create/list/get/destroy/set_model）
- chat_room.*：房间内操作（send/permissions/compact/resolve_permission/abort/update_context）
- agent.*：agent 级（model.list/stats/config.read/config.write/provider.models）
- settings.*：用户设置 KV（get/set）
- documents.* / blocks.*：知识库
- projects.list：项目聚合
- server.info：版本

## 配置契约

wem.json 的读写有两条特殊规矩，都在 config.rs：

**读出打码，写回还原。** agent.config.read 返回的 api_key 是 *** 加尾四位（原文不出 daemon）。表单不改就原样传回，daemon 按同 id provider 还原成真值（is_masked_key 判断）。空串表示清除，其他值是新的 key。前缀常量 MASKED_KEY_PREFIX 是这条契约的单一来源。

**写是合并语义。** agent.config.write 只覆盖表单管的字段（providers、default_model、max_tokens），文件里其余内容（hooks、mcp_servers 等手写配置）原样保留。写入走原子操作（先写临时文件再 rename）。

另外 config.rs 管两阶段提交的快照（read_config / commit_config），配合 daemon 的热重载使用，细节见 daemon.md。

## 上下文策略

context.rs 定义 ContextPolicy（压缩阈值 0.85、保留尾部 4 条、环境层开关），三级配置：wem.json [agent].context_policy（全局）< AgentConfig.context_policy（每 agent）< 代码默认值。DEFAULT_MAX_CONTEXT_TOKENS（200k）也在这——上下文窗口是模型属性，配置里每个模型条目可以声明 ctx 覆盖，每轮组装前按「模型声明 > 全局默认」解析（loop_runner 调 ContextManager::set_window_for_model）。

## 模块清单

| 模块 | 内容 |
|---|---|
| message | Message/Role/ContentBlock、投影规矩（头注释） |
| event | AgentEvent 目录、AgentEventNotification、Phase、SessionState |
| jsonrpc | RPC 编解码、错误码、PROTOCOL_VERSION |
| config | Config 类型、读写、打码契约、快照提交 |
| provider | ProviderInfo/ModelInfo/WireApi、normalize_model |
| chat_room | AgentConfig、CreateChatRoomRequest、ChatRoomSummary |
| context | ContextPolicy、DEFAULT_MAX_CONTEXT_TOKENS |
| permission | 权限规则、四态决策 |
| knowledge | Block/Document 类型 |
| paths / auth / project | 数据路径策略、token、项目锚定计算（git_status 也在这） |
| injection / hooks / stats | 上下文注入片段、hook 配置、统计快照 |
