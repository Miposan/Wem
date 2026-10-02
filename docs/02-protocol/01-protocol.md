# 02 · protocol：客户端和内核共用的那份契约（wem-protocol）

> 状态：定稿。
> 读完这篇你能回答：**协议层里到底放了什么？为什么它要单独成一个 crate？一条消息从用户输入到发给模型，中间必须守哪些规矩？事件怎么推给对方？**
> 它站在内核和客户端中间：上面是三个客户端，下面是内核；它自己只定义「两边说话用的形状」，不做任何业务。

## 这一层解决什么问题

wem-protocol 大约 2000 行，放的是客户端和内核之间的约定：消息长什么样、有哪些事件、RPC 怎么编解码、配置怎么读写。TUI 和桌面端都依赖它，但都不依赖 wem-core——TUI 的依赖清单里只有 wem-protocol。

为什么非要单独拆出这一层？因为 TUI 要跟内核说话，但不该把内核的代码也编译进去。分成独立的 crate 之后有两点好处：内核怎么改，客户端不用重编；协议一变，daemon 和客户端在编译时就立刻报错，不用等跑起来才发现两边对不上。

这层只放数据类型和两个常量。一个是 DEFAULT_PORT，它是两端共用的连接端口——daemon 在 wem.json 或 `--port` 参数里改，客户端在 `WEM_PORT` 环境变量里改。另一个是打码契约（在 config.rs 里的 `is_masked_key`），它是 API key 的往返约定：daemon 读配置时把 key 打码成「`***` 加尾四位」，表单写回时按这个标记把真 key 还原回去。

**配置文件的查找和读写曾经也放在这一层，后来下沉到了 daemon 的 config_file。** 原因是配置文件是 daemon 的资产：TUI 现在完全不读它——连接端口用常量，主题用自己的状态文件。东西跟着它的主人走，这一层就只剩下两边真共享的东西。

## 消息模型：一条消息从输入到模型

先把一条消息走完全程，规矩在过程里自然就出来了。

你在 TUI 里输入「修一下测试」按回车。这句话变成一条 user 消息：角色是 User，内容是一个 Text 块。它经过 `session.send` 存进事件流。

loop 拿到这轮要发的消息，交给 provider。provider 负责把它翻译成各家 API 要的格式，翻译的细节在 provider 文档里讲。

模型的回复是一条 assistant 消息，里面可能有三种块：

- Thinking，思考过程。deepseek 和 glm 的思考链在 Chat 协议里走 reasoning_content 字段，Anthropic 用 thinking 块。工具这一轮的思考链必须回传——模型要看到自己上一步想了什么，推理才接得上。完整的回传规矩写在 message.rs 的头注释里，三个 provider 各自遵守
- Text，正文
- ToolUse，模型想调工具。它带一个 id，后面靠这个 id 配对

工具执行完之后，结果包装成 user 消息里的 ToolResult 块，其中的 tool_use_id 指回发起它的那次调用。

### 规矩一：ToolUse 和 ToolResult 必须配对

Anthropic 的接口在这一点上要求很严：assistant 消息里每一个 tool_use，后面必须紧跟一条 user 消息，里面装着 id 相同的 tool_result。少一个、多一个、顺序不对，接口一律返回 400。deepseek 的 Anthropic 兼容端点同样严格，这是实测踩出来的。

为了守住这条规矩，有三道防线，各管一段。

第一道在正常流程里。工具批次执行完之后，结果按模型发起的顺序回填。这里有个坑：工具是并发执行的，返回顺序是完成顺序，跟发起顺序不一样，而 Anthropic 要求 tool_result 和 tool_use 保持同序。所以执行完要按发起顺序重排一遍，做这件事的代码是 loop_runner 里的 `reorder_tool_results`。

第二道在中断的时候。你按下 Ctrl+C，模型已经发起的工具调用可能刚落了库、还没执行。loop 这时补一条「已取消」的 ToolResult，让配对完整。不补的话，下次组装上下文时，历史里就留下一个没有结果的调用，一发出去就是 400。

第三道在组装出口，代码是 context/validate.rs 的 `ensure_tool_pairing`。前两道保证新产生的数据是干净的，但历史里可能还存着以前出错时留下的坏数据。第三道在每一次组装要发送的内容时检查一遍，把没有配对的 ToolUse 从发送内容里删掉。注意它只删发送出去的内容，历史本身不动。

三道防线的分工很清楚：前两道让落库的数据是对的，第三道保证不管历史里有什么，发出去的请求都是合法的。

### 规矩二：Thinking 只出现在 assistant 消息里

回传的时候各家协议各有各的格式，投影规则写在 message.rs 的头注释里。这里容易出错的一点是：工具轮的思考链必须回传，否则模型看不到自己上一步想了什么，下一步的推理就会断掉。

### 规矩三：图片存路径，不存字节

内部的模型里，Image 块存的是文件路径。真要发给模型的时候，才去读文件、编码成 base64、翻译成各家要的格式。编码结果是带缓存的——历史里的图片每一轮请求都会重发，不缓存的话，每轮都要读一次磁盘再加一次编码。

模型没声明 vision 能力却收到图片时，图片会降级成一句文字说明。为什么要降级而不是照发？给不支持图片的模型发图，接口直接 400，降级是唯一可行的处理办法。

## 事件流：内核主动往客户端推的东西

daemon 通过 WebSocket 推 AgentEvent。每条事件都带上 session_id——daemon 是把所有房间的事件都广播出去的，客户端按自己正在看的房间过滤。

事件清单：

| 类别 | 事件                                                   | 谁消费                     |
| ---- | ------------------------------------------------------ | -------------------------- |
| 流式 | TextDelta、ThinkingDelta                               | 聊天区实时渲染             |
| 工具 | ToolCallBegin、ToolProgress、ToolCallEnd、StepProgress | 工具卡                     |
| 输入 | InputQueued、InputClaimed                              | 排队区（忙时投递的可见性） |
| 状态 | PhaseChanged、Usage                                    | 状态栏的上下文占用百分比   |
| 交互 | PermissionRequired、UserQuestionRequired、SystemNotice | 审批浮层、提问面板、提示条 |
| 边界 | LoopEnd、RunSettled、Error                             | 界面恢复输入               |

（完整枚举与字段以 `event.rs` 为准——旧客户端读新事件时未知变体被 serde 默认值兜底，这也是新增事件不破坏兼容的来源。）

事件里有**两个位置容易搞混**，它们是两个不同的时机。

LoopEnd 在每个工具批次做完的时候发：一次模型调用加一轮工具执行结束了，但后面可能还有——自动压缩触发之后 loop 会继续转，排队的消息也会让它继续转。RunSettled 只在一切都结束之后才发：不会再有自动重试、不会再压缩、也没有排队的消息了。

界面上「恢复成可以输入的状态」要用 RunSettled。LoopEnd 现在没有界面消费者，它是留给以后的 hook 系统的：hook 需要知道每一个 loop 的边界。这个区分学自 Pi，调研记录在 pi 笔记里。

## RPC：请求怎么编、怎么解

传输层是 WebSocket 上的 JSON-RPC 2.0。编解码在 jsonrpc.rs，daemon 和客户端共用这一份实现。以前不是这样——daemon 和 TUI 各自拼 JSON，同一个协议有两份代码；后来下沉到协议层，两边各自只剩下自己的连接管理。

消息有三种。Request 带 id，必须有应答。Response 的 result 和 error 只会出现其中一个。Notification 没有 id，用来推事件。`parse_frame` 把一段文本解析成这三种之一，形状不对就返回 None，由调用方回一个解析错误。

错误码沿用了 JSON-RPC 标准的三个：解析错误、参数错、内部错误。另外加了三个自己的：`-32001` 表示要找的东西不存在，`-32002` 表示版本冲突，`-32003` 表示知识块循环引用。

`PROTOCOL_VERSION` 是一个手写的数字，当前是 1。它和 `GIT_VERSION` 分工不同。GIT_VERSION 是编译时取的 git 哈希，标识「这是哪一次构建」——daemon 是常驻进程，改了代码不重启的话，连着的还是旧的，客户端靠对比它来发现。PROTOCOL_VERSION 标识的是「协议本身改了没有」——以后发布出去了，客户端和 daemon 各自升级、版本可能差得很远，这时候靠这个数字判断两边还能不能对话。协议做了不兼容的改动，就把它加一。

method 按命名空间划分：

- sessions.*：房间的增删查、切模型
- session.*：发消息 / 排队撤回、审批与提问回答、中止、压缩、清空、撤销（rewind）、任务控制、文件列表、历史检索、roster
- agent.*：模型列表、统计、配置读写、日志、从服务商拉模型
- settings.*：用户设置的读和写
- documents.* / blocks.*：知识库
- projects.list：项目列表
- server.info：版本

（方法名的唯一来源是 `rpc.rs` 的常量表，daemon 的 match 分支按它分派；这里只给出命名空间的划分。）

## 配置契约：API key 怎么来回

配置读写有两套规矩，两套都跟 API key 有关。

第一套：读出来的是打码的。`agent.config.read` 返回的 api_key 是「`***`」加最后四位，完整的 key 不出 daemon。为什么要显示成这样、而不是干脆不显示？因为表单需要告诉用户「已经设置过 key 了」，而尾四位能让用户认出是哪一把。

第二套：写回去的时候，打码值等于「没改」。用户在表单里没动 key，表单就把打码值原样传回来；动了就传新值；清空了就传空串。daemon 收到之后，按 provider 的 id 找到旧配置来还原：打码值换回旧 key，空串删掉明文、改用环境变量，其它值当作新 key。判断「这是不是一个打码值」的逻辑只有一份，就是 config.rs 里的 `is_masked_key`，所以改前缀格式只动一个地方。

写还是合并式的。`agent.config.write` 只改表单管的三个字段：providers、default_model、max_tokens。配置文件里用户手写的其它内容，比如 hooks、mcp_servers，原样保留。写文件用的是原子操作：先写临时文件，再改名替换，中间不会出现半个文件。

## 上下文策略和窗口默认值

`ContextPolicy` 放在这层，是因为它里面三个数字 daemon 和客户端都要用：压缩阈值默认 0.85，也就是上下文用到 85% 的时候触发压缩；压缩时保留最近 4 条消息；以及要不要注入环境信息。这三个值可以三级覆盖，从宽到严是：wem.json 的全局设置、每个 agent 的设置、代码里的默认值。

`DEFAULT_MAX_CONTEXT_TOKENS` 也在这层，值是 20 万 token，它是模型没声明窗口大小时的兜底。为什么需要兜底？因为窗口是模型自己的属性——deepseek 是 12.8 万，有的模型是 100 万——所以优先用模型自己声明的值，在配置的模型条目里写 ctx 字段就行，没声明才用这个兜底。每次组装上下文之前都会重新取一遍，切换模型之后窗口也跟着变。

## 模块清单

| 模块       | 放什么                               |
| ---------- | ------------------------------------ |
| message    | 消息和内容块的定义，投影规矩在头注释 |
| event      | 事件目录、通知包装、会话状态         |
| jsonrpc    | RPC 编解码、错误码、协议版本号       |
| config     | 配置类型、读写、打码、快照           |
| provider   | ProviderInfo、ModelInfo、WireApi     |
| session    | AgentConfig、建房请求、房间摘要      |
| context    | ContextPolicy、默认窗口              |
| permission | 权限规则、决策四态                   |
| knowledge  | Block、Document                      |
| paths      | 数据在哪、配置在哪、日志在哪         |
| auth       | 连接钥匙的生成和校验                 |
| project    | 项目锚定：项目根、项目名、git 状态   |
| injection  | 注入上下文的片段格式                 |
| hooks      | hook 配置                            |
| stats      | 统计快照                             |

---

**上一篇** [01-overview/02-interfaces.md](../01-overview/02-interfaces.md) 从客户端那边看这份契约；这一篇换到实现这边，看协议层里装了些什么。**下一篇** [03-session/01-session-model.md](../03-session/01-session-model.md)——进内核，先看「一次对话」是怎么存的。
