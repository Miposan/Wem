# 协议层设计（wem-protocol）

> 状态：定稿（2026-10-02）。
> 方法名与事件枚举的**唯一来源是代码**（`rpc.rs` / `event.rs`），本文只讲规矩与形状、不逐个复刻清单。

## 这层是什么

wem-protocol 大约 2000 行，放的是客户端和内核之间的约定：消息长什么样、有哪些事件、RPC 怎么编解码、配置怎么读写。TUI 和桌面端都依赖它，但都不依赖 wem-core——TUI 的依赖清单里只有 wem-protocol。

为什么这样分：TUI 要跟内核说话，但不该把内核的代码也编译进去。分成独立的 crate 之后，内核怎么改，客户端不用重编；协议一变，daemon 和客户端编译时立刻报错，不用等跑起来才发现对不上。

这层只放数据类型和两个常量。DEFAULT_PORT 是两端共用的连接端口——daemon 在 wem.json 或 --port 参数里改，客户端在 WEM_PORT 环境变量里改。打码契约（config.rs 的 is_masked_key）是 API key 的往返约定：daemon 读配置时把 key 打码成「***加尾四位」，表单写回时按这个标记还原。

配置文件的查找和读写曾经也在这层，后下沉到 daemon 的 config_file。配置文件是 daemon 的资产，TUI 现在完全不读它——连接端口用常量，主题用自己的状态文件。

## 消息模型

先看一条消息从输入到模型的全过程，规矩在过程里自然出现。

你在 TUI 输入「修一下测试」按回车。这句话变成一条 user 消息：角色是 User，内容是一个 Text 块。它经过 session.send 存进事件流。

loop 拿到这轮要发的消息，交给 provider。provider 负责把它翻译成各家 API 要的格式，翻译细节在 provider 文档里讲。

模型回复是一条 assistant 消息，里面可能有三种块：

- Thinking，思考过程。deepseek 和 glm 的思考链在 Chat 协议里走 reasoning_content 字段，Anthropic 用 thinking 块。工具轮的思考链必须回传——模型要看自己上一步想了什么，推理才接得上。完整的回传规矩写在 message.rs 的头注释里，三个 provider 各自遵守
- Text，正文
- ToolUse，模型想调工具。带一个 id，后面靠这个 id 配对

工具执行完，结果包装成 user 消息里的 ToolResult 块，tool_use_id 指回发起的调用。

### 规矩一：ToolUse 和 ToolResult 必须配对

Anthropic 的接口严格要求：assistant 消息里的每个 tool_use，必须紧跟着一条 user 消息，里面有相同 id 的 tool_result。少一个、多一个、顺序不对，接口都返回 400。deepseek 的 Anthropic 兼容端点同样严格，我们实测踩过。

守这条规矩的防线有三道，各管一段。

第一道在正常流程里。工具批次执行完，结果按模型发起的顺序回填。这里有个坑：工具是并发执行的，返回顺序是完成顺序，和发起顺序不一样，而 Anthropic 要求 tool_result 跟 tool_use 同序。所以执行完要按发起顺序重排一遍，重排的代码是 loop_runner 里的 reorder_tool_results。

第二道在中断时。你按 Ctrl+C，模型已经发起的工具调用可能刚落库、还没执行。loop 补一条「已取消」的 ToolResult，让配对完整。不补的话，下次组装上下文，历史里就有一个没有结果的调用，发出去就是 400。

第三道在组装出口，代码是 context/validate.rs 的 ensure_tool_pairing。前两道保证新产生的数据是干净的，但历史里可能存着以前出错时留下的坏数据。第三道在每次组装发送内容时检查一遍，把没有配对的 ToolUse 从发送内容里删掉。只删发送内容，历史本身不动。

三道的分工：前两道让落库的数据是对的，第三道保证不管历史里有什么，发出去的请求合法。

### 规矩二：Thinking 只出现在 assistant 消息里

回传时各协议有各家的格式，投影规则在 message.rs 头注释里。容易出错的一点：工具轮的思考链必须回传，否则模型看不到自己上一步想了什么，下一步的推理会断。

### 规矩三：图片存路径不存字节

内部模型里 Image 块存的是文件路径。真要发给模型时才读文件、编码成 base64，翻译成各家要的格式。编码结果有缓存——历史里的图片每轮请求都会重发，不缓存的话每轮都要读一次磁盘加一次编码。

没声明 vision 能力的模型收到图片时，图片降级成一句文字说明。给不支持图片的模型发图，接口直接 400，降级是唯一可行的处理。

## 事件流

daemon 通过 WebSocket 推 AgentEvent。每条事件带上 session_id——daemon 广播所有房间的事件，客户端按自己正在看的房间过滤。

事件清单：

| 类别 | 事件 | 谁消费 |
|---|---|---|
| 流式 | TextDelta、ThinkingDelta | 聊天区实时渲染 |
| 工具 | ToolCallBegin、ToolProgress、ToolCallEnd、StepProgress | 工具卡 |
| 输入 | InputQueued、InputClaimed | 排队区（忙时投递的可见性） |
| 状态 | PhaseChanged、Usage | 状态栏的上下文占用百分比 |
| 交互 | PermissionRequired、UserQuestionRequired、SystemNotice | 审批浮层、提问面板、提示条 |
| 边界 | LoopEnd、RunSettled、Error | 界面恢复输入 |

（完整枚举与字段以 `event.rs` 为准——旧客户端读新事件时未知变体被 serde 默认值兜底，这也是新增事件不破坏兼容的来源。）

LoopEnd 和 RunSettled 是两个不同的时机，容易搞混。LoopEnd 在每个工具批次做完时发：一次模型调用加一轮工具执行结束了，但后面可能还有——自动压缩触发后 loop 会继续转，排队的消息也会让它继续转。RunSettled 只在一切都结束之后发：不会再有自动重试、不会再压缩、没有排队的消息了。

界面上「恢复可以输入的状态」要用 RunSettled。LoopEnd 现在没有界面消费者，它是留给以后 hook 系统的：hook 需要知道每个 loop 的边界。这个区分学自 Pi，调研记录在 pi 笔记里。

## RPC

传输层是 WebSocket 上的 JSON-RPC 2.0。编解码在 jsonrpc.rs，daemon 和客户端共用这一份实现。曾经 daemon 和 TUI 各自拼 JSON，同一个协议两份代码，后来下沉到协议层，两边只剩各自的连接管理。

三种消息。Request 带 id，必须有应答。Response 的 result 和 error 只会出现其中一个。Notification 没有 id，用来推事件。parse_frame 把一段文本解析成这三种之一，形状不对返回 None，调用方回解析错误。

错误码用了 JSON-RPC 标准的三个：解析错误、参数错、内部错误。另外加了三个自己的：-32001 是要找的东西不存在，-32002 是版本冲突，-32003 是知识块的循环引用。

PROTOCOL_VERSION 是一个手写的数字，当前是 1。它和 GIT_VERSION 分工不同。GIT_VERSION 是编译时取的 git 哈希，标识「这是哪次构建」——daemon 是常驻进程，改了代码不重启的话，连着的还是旧的，客户端靠对比这个发现。PROTOCOL_VERSION 标识「协议本身改了没有」——以后发布出去了，客户端和 daemon 各自升级，版本可能差很远，这时候靠这个数字判断两边还能不能对话。协议做了不兼容的改动就把它加一。

method 的命名空间：

- sessions.*：房间的增删查、切模型
- session.*：发消息 / 排队撤回、审批与提问回答、中止、压缩、清空、撤销（rewind）、任务控制、文件列表、历史检索、roster
- agent.*：模型列表、统计、配置读写、日志、从服务商拉模型
- settings.*：用户设置的读和写
- documents.* / blocks.*：知识库
- projects.list：项目列表
- server.info：版本

（方法名的唯一来源是 `rpc.rs` 的常量表，daemon 的 match 分支按它分派；这里只给命名空间的划分。）

## 配置契约

配置读写有两套规矩，都跟 API key 有关。

第一套：读出来的是打码的。agent.config.read 返回的 api_key 是「***」加最后四位，完整的 key 不出 daemon。为什么要显示成这样而不是不显示：表单需要告诉用户「已经设置过 key 了」，尾四位让用户认出是哪一个。

第二套：写回去的时候打码值等于「没改」。用户在表单里没动 key，表单就把打码值原样传回来；动了就传新值；清空了就传空串。daemon 收到后按 provider 的 id 找到旧配置来还原：打码值换回旧 key，空串删掉明文、改用环境变量，其他值当新 key。判断「是不是打码值」的逻辑只有一份，就是 config.rs 里的 is_masked_key，改前缀格式只动一个地方。

写是合并式的。agent.config.write 只改表单管的三个字段：providers、default_model、max_tokens。配置文件里用户手写的其他内容，比如 hooks、mcp_servers，原样保留。写文件用原子操作：先写临时文件，再改名替换，中间不会出现半个文件。

## 上下文策略和窗口默认值

ContextPolicy 放在这层，是因为里面三个数字 daemon 和客户端都要用：压缩阈值默认 0.85，上下文用到 85% 触发压缩；压缩时保留最近 4 条消息；要不要注入环境信息。配置可以三级覆盖，从宽到严是：wem.json 的全局设置、每个 agent 的设置、代码里的默认值。

DEFAULT_MAX_CONTEXT_TOKENS 也在这，值是 20 万 token，是模型没声明窗口大小时的兜底。窗口是模型的属性——deepseek 12.8 万，有的模型 100 万——所以优先用模型自己声明的值，在配置的模型条目里写 ctx 字段就行，没声明才用这个兜底。每次组装上下文前都重新取一遍，切换模型后窗口跟着变。

## 模块清单

| 模块 | 放什么 |
|---|---|
| message | 消息和内容块的定义，投影规矩在头注释 |
| event | 事件目录、通知包装、会话状态 |
| jsonrpc | RPC 编解码、错误码、协议版本号 |
| config | 配置类型、读写、打码、快照 |
| provider | ProviderInfo、ModelInfo、WireApi |
| session | AgentConfig、建房请求、房间摘要 |
| context | ContextPolicy、默认窗口 |
| permission | 权限规则、决策四态 |
| knowledge | Block、Document |
| paths | 数据在哪、配置在哪、日志在哪 |
| auth | 连接钥匙的生成和校验 |
| project | 项目锚定：项目根、项目名、git 状态 |
| injection | 注入上下文的片段格式 |
| hooks | hook 配置 |
| stats | 统计快照 |
