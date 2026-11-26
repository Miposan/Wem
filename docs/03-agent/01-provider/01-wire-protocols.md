# 三大协议：Chat Completions、Responses、Messages

三家协议回答同一个问题：**把一段对话交给模型，把回答流式拿回来**。三份答卷长得完全不同，对话怎么拆、流怎么描述、工具结果放哪里，各有各的答案。接一个新模型、读这三个 wire 实现、排查协议层的怪事，都得先认识这三份答卷。先看差异有多大。同一条工具结果，模型调了 `read_file`、结果回来了，三家要求的长相就完全不同：

**Chat**：一条独立消息，角色是 `tool`，内容是字符串。

```json
{ "role": "tool", "tool_call_id": "call_1", "content": "……文件内容……" }
```

**Responses**：顶层 item，没有角色这个概念。

```json
{ "type": "function_call_output", "call_id": "call_1", "output": "……文件内容……" }
```

**Anthropic**：包进一条 user 消息的块里。

```json
{ "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "call_1",
  "content": [{ "type": "text", "text": "……文件内容……" }], "is_error": false }] }
```

**连一条工具结果都有三种写法。** 下面逐家认识这三份答卷，最后放一起对照；文中引到的 400 报文，都是从真实服务上实测抄下来的原话。

## 一、Chat Completions：角色消息，生态里的通用语

这是 OpenAI 最早铺开的一套对话接口，也是被使用最多的一套。今天能接上的模型服务商，大半都说自己「OpenAI 兼容」，兼容的就是它。它的世界观很简单：**一段对话，就是一个 `messages` 数组**。整个请求只干一件事：把这个数组 POST 给服务端，拿回模型的下一条回复。

### 对话是带角色的消息

数组里的每一条消息回答两个问题：**谁说的，说了什么**。角色有四种：

- `system`：对模型的设定和规矩（「你是 Wem 的 agent……」），放在对话最前面；
- `user`：用户说的；
- `assistant`：模型说的，也包括模型「想调工具」的请求，思考是模型说的话的一部分，跟 assistant 消息一起走，装在一个叫 `reasoning_content` 的字段里（下面的例子里就能看到）；
- `tool`：工具执行的结果。它不是谁「说」的话，是程序跑出来的，但协议照样把它当对话的一员排进数组。

先说一个前提：**模型没有记忆**。服务端不记得你之前聊过什么，对话历史完全靠客户端每轮把整个 `messages` 数组重新发一遍来维持。你感觉到的「连续对话」，在协议层面是「把前四条消息发过去，收到第五条」。

### 拿一个例子走一遍

场景是「帮我看看这张报错截图」：这一轮既要发文字、又要发图，模型还要调工具读源码，几样东西都齐了。整个请求的骨架是这样：

```json
POST {base_url}/chat/completions
{
  "model": "glm-5.3",
  "messages": [ /* 四条，下面逐条看 */ ],
  "tools": [{ "type": "function", "function": { "name": "read_file", "description": "……", "parameters": {} } }],
  "stream": true
}
```

`messages` 里的四条就是这次对话的全部内容。

**第一条，system：模型的设定，对话开始前就位。**

```json
{ "role": "system", "content": "……" }
```

**第二条，user：用户的话，还有图。**

```json
{ "role": "user", "content": [
    { "type": "text", "text": "帮我看看这个报错，源码在 main.ts" },
    { "type": "image_url", "image_url": { "url": "data:image/png;base64,iVBOR…" } } ] }
```

`content` 在这里不再是字符串，升级成了**块数组**：纯文字时用字符串最省事，一旦带图就得拆块，文字一块（`text`）、图片一块（`image_url`）。图片的 `url` 不是链接，是 `data:` 开头的 base64，**图片的字节被直接塞进请求体**发过去。这里有一条硬限制：给不支持看图的模型发图，服务端直接 400，所以发图前得知道这个模型能不能看图。

**第三条，assistant：模型这一步交出两样东西。**

```json
{ "role": "assistant",
  "reasoning_content": "先看截图里的报错，再读源码定位……",
  "tool_calls": [{ "id": "call_1", "type": "function",
      "function": { "name": "read_file", "arguments": "{\"path\":\"main.ts\"}" } }] }
```

先看**思考**。`reasoning_content` 字段装着模型动手前的推理（「先看截图报错，再读源码定位……」）。这个字段**不是 OpenAI 官方的**，是 deepseek 起头、glm/kimi/qwen 跟随的事实标准。它随消息进历史，下一轮全量发回时**必须带上**：**只要开着思考**（`thinking` 给 `enabled`），少一条就回 400，原文是 `The reasoning_content in the thinking mode must be passed back to the API.`；关掉思考则不带也行。为什么非要带：模型要看到自己上一步想了什么，推理才接得上。

再看 `tool_calls`：模型决定调工具，每一项是一次调用，`id` 是这次调用的编号（配对用的，见下一条），`function.name` 是工具名，`arguments` 是工具参数。`arguments` 是 **JSON 字符串**，不是 JSON 对象：模型逐字生成文本，参数对它就是一段要写出来的文字，协议干脆让它以字符串形态传输，发送方序列化、接收方解析。

**第四条，tool：工具跑完的结果。**

```json
{ "role": "tool", "tool_call_id": "call_1", "content": "……文件内容……" }
```

`tool_call_id` 指回第三条里那个 `id`，模型靠这个编号知道「这条结果对应我发起的那次调用」。规矩：**assistant 带 `tool_calls` 时，紧跟的下一条（或几条）必须是全部对应的 tool 消息**，中间插不进别的消息。插了 user 消息，服务端直接回 400：`An assistant message with 'tool_calls' must be followed by tool messages responding to each 'tool_call_id'.`

请求级还剩两样。`tools` 数组声明**这次请求模型能用哪些工具**（名字、描述、参数的 JSON Schema），模型能「看见」的工具全在这里，不在这里的它不知道存在。`stream: true` 表示回复要流式拿。

工具说明非要走这个专门字段、写进 system 消息不行？

- 三家在这件事上答案一致，原因藏在服务端的实现里：**tools 字段就是服务端替你把工具说明注入 prompt 的标准格式**。OpenAI 官方明说：函数在底层被注入 system 消息，语法是模型训练过的，照 input token 计费；Anthropic 在带 tools 的请求里自动加一段启用工具的特殊 system 提示，按模型收 264~804 token。所以两条路给模型看的东西同源、花的钱一样，差别全在保证上：字段触发的注入格式是模型训练时绑定的，模型才认、才会按协议形状发起结构化调用，strict 校验、tool_choice 强制、finish_reason=tool_calls 这些能力也只挂在字段上；手写进上下文的说明模型训练时没见过，格式遵守全凭自觉。自托管开源模型是另一个世界：Qwen 官方文档明说函数调用本质是提示工程、模型输入可以手工构造，但也点名 ReAct 这类基于停止词的老模板会被推理模型的思考文本弄乱。托管 API 上没有这条岔路。

下一轮呢？这四条原样保留，**连同思考、连同图**。模型对工具结果的回应作为新的 assistant 消息接在后面，整个数组再次全量发出去。周而复始。

### 流式回复：一次一点地来

不开流式（`stream: false`），服务端等模型全部写完，一次性回一个完整 JSON。开了流式（`stream: true`），服务端不等：模型一边生成，HTTP 连接一边把已生成的部分推回来。载体是 SSE（Server-Sent Events）：同一个连接上，一段一段地发 `data: {json}` 行，每行叫一个**分块（chunk）**。

每个分块里装的是**这一小段新增的内容**，字段叫 `delta`：正文来一段就是 `{"delta":{"content":"帮我"}}`，再来一段 `{"delta":{"content":"看一下"}}`……界面能逐字打出模型的回复，靠的就是它。思考也一样流式地来：`{"delta":{"reasoning_content":"先看…"}}` 一段接一段，界面上思考块逐字滚动就是它。分块的壳上还有 id（同一条流所有分块相同）、model、created 和 `choices[].index`。工具调用在流里也靠这个 index 分槽，下一节讲怎么用。

### 工具调用在流里的样子

并行工具调用的参数在流里交错到达，这是本节最难的部分。模型一次要调**两个**工具（比如同时读文件和搜索）时，两份参数是**交错生成**的：读文件的参数写一点，搜索的参数写一点，再回头写读文件的。协议靠**位置编号（index）**区分哪段参数属于哪个调用，规矩三条：

- 每个调用有一个 index（0、1、2……）；
- **id 和工具名只在这个调用的第一个分块里出现一次**；
- 之后的参数分块**只带 index**，不再带 id。

收的一方要记一张「index → id」的表：每来一个参数片段，查表归到对应的调用上，接在它已经拼出的参数后面。看一段真实到达的序列（逐字取自 `chat_client.rs` 的测试样例）：

```text
{"choices":[{"delta":{"tool_calls":[
    {"index":0,"id":"call_a","function":{"name":"read_file","arguments":""}},
    {"index":1,"id":"call_b","function":{"name":"grep","arguments":""}}]}}]}
{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"pa"}}]}}]}
{"choices":[{"delta":{"tool_calls":[{"index":1,"function":{"arguments":"{\"q\""}}]}}]}
```

第一行：两个工具同时开始，index 0 是 `call_a`（读文件）、index 1 是 `call_b`（搜索），这是唯一一次带 id；第二行：0 号的参数长了一截，是 `{"pa`；第三行：1 号的参数是 `{"q`。往后交错下去，最终 0 号拼成 `{"path":"main.ts"}`、1 号拼成 `{"q":"main"}`。如果不查表、按到达顺序硬拼，两份参数就串了。

为什么客户端必须自己扛这件事？请求里有个 `parallel_tool_calls` 开关，我们发 `true`：执行层对可并发的工具调用本来就并批执行，发 `false` 反而会把 glm/kimi 这类听话的端点掐成串行，每轮多一次完整请求。deepseek 参数表里根本没有这个参数，发了也不生效，工具照旧并行生成。协议给的开关靠不住，正确性只能靠收方自己拼对。

### 怎么知道说完了：finish_reason 与 [DONE]

每个分块带一个 `finish_reason` 字段：生成期间是 null，结束时给一个值，告诉客户端**为什么停**：

- `stop`：模型认为说完了；
- `tool_calls`：模型要调工具，正文给完了，等客户端执行完、带着结果发起下一轮；
- `length`：被输出上限截断，话没说完；
- `content_filter`：内容被安全策略拦下。

兼容端点还会自造值：deepseek 官方就多一个 `insufficient_system_resource`（服务端资源不足）。

流的末尾还有两个收尾信号。一个是**用量分块**：请求带上 `stream_options: {include_usage: true}`，结束前会多来一个不带内容、只带 `usage`（这次输入输出了多少 token）的分块，计费和统计靠它。另一个是最后一行 `data: [DONE]`：一个字面量，宣告流结束，之后服务端关闭连接。

### OpenAI 官方没有、生态通行的扩展

例子里已经见过 `reasoning_content` 这个 OpenAI 官方没有的字段。这类「生态扩展」还有几处，写 Chat 方言的客户端都得接：

- **思考的字段名各家没统一**：`reasoning` / `reasoning_content` / `reasoning_text` 都真实存在，成熟的客户端是挨个探测、取第一个非空的；
- **思考开关 `thinking: {type: "enabled"/"disabled"}`**：同样不是 OpenAI 官方字段（OpenAI 侧的思考旋钮是官方参数 `reasoning_effort`）；deepseek 官方定义了它，glm、kimi 跟随；
- **输出上限双字段**：OpenAI 弃用了 `max_tokens`、改推 `max_completion_tokens`（o1/o3 系列只认新的），大量兼容端点反过来只认旧的。我们两个字段同时发，各取所需。

这些在 OpenAI 官方文档里都查不到，长在各家自己的文档里（deepseek 官方参数表就有 `thinking` 和 `reasoning_content`）。对接兼容端点，要按各家文档加实测来接，不能只看 OpenAI 标准文档。

### 请求字段全表

前面只走了例子里用到的字段。官方参数表（OpenAI 参考 + deepseek 参数表合并）一并列全，「我们」一列是 Wem 的字段集（出处：chat_client.rs 的 stream_chat）：

| 字段 | 干什么 | 我们 |
|---|---|---|
| `model` | 这次请求哪个模型 | 发 |
| `messages` | 对话数组 | 发 |
| `stream` | 流式开关 | 发（true） |
| `stream_options.include_usage` | 流末多回一个 usage 专用分块 | 发 |
| `temperature` | 采样温度（0~2，默认 1） | 发（>0 才有意义值） |
| `top_p` | 核采样（官方建议与 temperature 二选一） | 不发 |
| `stop` | 命中即停的字符串（最多 4 个） | 不发 |
| `presence_penalty` / `frequency_penalty` | 抑制新话题 / 抑制重复 | 不发 |
| `seed` | 采样种子（尽力可复现） | 不发 |
| `max_completion_tokens` | 输出上限（新名） | 与旧名双发 |
| `max_tokens` | 输出上限（OpenAI 已弃用；多数兼容端点只认它） | 双发 |
| `n` | 一次生成几条候选 | 不发（默认 1） |
| `response_format` | 强制输出格式（text / json_object / json_schema） | 不发 |
| `logprobs` / `top_logprobs` / `logit_bias` | token 概率与偏置（老旋钮） | 不发 |
| `tools` | 工具声明 | 非空才发 |
| `tool_choice` | 强制/禁止/指定工具（auto / none / 指定函数） | 不发 |
| `parallel_tool_calls` | 并行工具开关（默认 true） | 发（true；deepseek 参数表无此参数） |
| `reasoning_effort` | 思考强度（OpenAI 官方，none 到 xhigh 六档） | 可选（会话档位） |
| `thinking` | 思考开关（deepseek 官方扩展，glm/kimi 跟随） | 可选 |
| `prompt_cache_key` / `prompt_cache_retention` | 显式缓存路由（官方；retention 24h/7d） | 不发（自动前缀缓存够用） |
| `user` / `metadata` / `service_tier` / `store` | 终端用户标识 / 附注 / 服务档位 / 存档补全 | 不发 |
| `modalities` / `audio` / `web_search_options` | 多模态输出 / 语音输出 / 服务端联网搜索 | 不发 |
| `functions` / `function_call` | 旧版函数调用（已弃用，被 tools 取代） | 不发 |

usage 对象（usage 分块与非流式响应里同款）：`prompt_tokens` / `completion_tokens` / `total_tokens`，细节在 `prompt_tokens_details.cached_tokens`（缓存命中）、`completion_tokens_details.reasoning_tokens`（思考 token，已含在 completion 里，统计时别重复加）。deepseek 的缓存计数换了一对名字：`prompt_cache_hit_tokens` / `prompt_cache_miss_tokens`。

小结（第四节对照要用）：对话是一个带角色的消息数组；user 消息能带图（content 升级成块数组，图片 base64 内嵌）；assistant 消息上长着思考和工具调用，工具参数是字符串；工具结果是独立的 tool 消息、必须紧跟；流式是无名的 delta 分块，靠 finish_reason 和 `[DONE]` 收尾。

## 二、Responses：item 与事件的溯源流

### 世界观：item 与事件

这是 OpenAI 的新一代接口，把「对话」重新拆成两个一等公民：**item** 和**带类型的事件**。消息、工具调用、工具结果、思考都是独立的 item；流的每一步都是一个有名字的事件。codex 把全部注押在它上面（配置里写 `chat` 会被显式拒绝，报错文案直接指路改用 responses），deepseek 也提供了端点。设计上更像一条可以逐步断言的记录流，而不是一串角色消息。

### 拿一个例子走一遍

同一个场景，用 Responses 写出来。骨架：

```json
POST {base_url}/responses
{
  "model": "deepseek-v4-flash",
  "input": [ /* 五条，下面逐条看 */ ],
  "tools": [{ "type": "function", "name": "read_file", "description": "……", "parameters": {} }],
  "stream": true
}
```

**第一条，system：系统指示的两种放法之一。**

```json
{ "role": "system", "content": "……" }
```

系统指示可以放 `instructions` 字段，也可以作为 `input` 的第一条 system 消息。我们走后者。

**第二条，user：文字和图。**

```json
{ "role": "user", "content": [
    { "type": "input_text", "text": "帮我看看这个报错，源码在 main.ts" },
    { "type": "input_image", "image_url": "data:image/png;base64,iVBOR…" } ] }
```

**图片放在 user 消息的 content 块数组里**（`input_image`，同样是 base64 内嵌）。

**第三条，reasoning：思考是独立的一条。**

```json
{ "type": "reasoning", "content": [{ "type": "reasoning_text", "text": "先看报错再读源码……" }] }
```

**思考是独立的顶层 item**（`reasoning`，明文装在 `reasoning_text` 里）；下一轮原样回传，模型的推理就接得上，不像 Chat 那样靠扩展字段。

**第四条，function_call：模型要调工具。**

```json
{ "type": "function_call", "call_id": "call_1", "name": "read_file", "arguments": "{……}" }
```

工具调用是**顶层 item，没有 role**；工具声明也是**平铺**的（没有 `function` 包一层），`arguments` 同样是 JSON 字符串。

**第五条，function_call_output：工具的结果。**

```json
{ "type": "function_call_output", "call_id": "call_1", "output": "……文件内容……" }
```

工具结果同样是**顶层 item**，靠 `call_id` 配回调用，且必须紧跟对应的调用。中间插一条别的、或者干脆不给结果，都是 400：`No tool output found for tool call call_1.`

item 家族还有几样我们用不到的：`custom_tool_call` / `custom_tool_call_output`（语法约束工具的调用与结果）、`web_search_call` / `image_generation_call`（服务端工具的调用条目）。

### 流式回复：一串带类型的事件

流里每个 SSE data 是一个带 `type` 的事件（每个事件还带一个 `sequence_number` 流水号，按序递增，收方可以用它检查有没有漏事件）：

- 起手 `response.created`、`response.in_progress`；
- 正文 `response.output_text.delta`（增量在 `delta` 字段）；
- 工具参数 `response.function_call_arguments.delta`，靠 `item_id` 认领归属；
- 条目成形时补 `response.output_item.added` / `response.output_item.done`；
- 思考是 `response.reasoning_text.delta`（deepseek）或 `response.reasoning_summary_text.delta`（OpenAI 官方），同一件事又是两个名字；
- 收尾是一场带完整用量的事件：`response.completed`（正常）、`response.incomplete`（被 `max_output_tokens` 截断，同样带 usage）、`response.failed`（出错）。

官方事件全集里还有 `response.queued`（排队）、`refusal.delta`（拒答增量）、各类 `.done` 事件（整段成形）和服务端工具（联网搜索、代码解释器）的事件。上面这些是 Wem 实际消费的子集。

工具调用有两个编号：`item_id` 标识流里的这一条 function_call，`call_id` 标识模型发起的这一次调用。参数增量只带 `item_id`，后续 `function_call_output` 和 Wem 的工具执行事件使用 `call_id`。因此解析器在 `output_item.added` 时记住两者的对应关系，参数增量、条目完成和工具结果都统一改用 `call_id`。

**OpenAI 官方的流没有 `data: [DONE]`**，结束由最后一个事件宣告；deepseek 的实现却在末尾补了一个 `[DONE]`（官方参考明说），收方两种收尾都要认。

协议还提供 `store` / `previous_response_id` 这类**有状态**能力：让服务端记住上一次的回答，下次只发增量；`include` 里还能要思考的加密形态跨请求携带（`reasoning.encrypted_content`）。兼容端点大多没有这些（deepseek 官方参数表里没有这几个字段）；我们走无状态全量，连 `store` 字段都不发。另有一条行为要记住：**不支持的参数被静默忽略**，打错字段不会报错，只会没效果。

### 请求字段全表

官方参数表（OpenAI 参考 + deepseek 参数表合并）一并列全，「我们」一列是 Wem 的字段集（出处：responses_client.rs 的 stream_responses）：

| 字段 | 干什么 | 我们 |
|---|---|---|
| `model` | 这次请求哪个模型 | 发 |
| `input` | item 数组（或纯字符串） | 发 |
| `stream` | 流式开关 | 发（true） |
| `temperature` / `top_p` | 采样（0~2） | temperature 发（>0）；top_p 不发 |
| `max_output_tokens` | 输出上限（Responses 用这个名字，不是 max_tokens） | 发 |
| `tools` | 工具声明（平铺） | 非空才发 |
| `tool_choice` | 强制/禁止/指定工具 | 不发 |
| `parallel_tool_calls` | 并行工具开关 | 发（true；deepseek 忽略） |
| `reasoning.effort` | 思考强度（deepseek 档位 none/low/high/max） | 可选 |
| `instructions` | 系统指示（与 input 首条 system 消息等价） | 不发（走 input 首条 system） |
| `store` / `previous_response_id` / `conversation` | 服务端保存本次回答 / 引用上次回答 / 服务端会话对象 | 不发（无状态全量） |
| `include` | 索要额外字段（如 reasoning.encrypted_content） | 不发 |
| `truncation` | 超窗截断策略（只有 auto 一种） | 不发（deepseek 超窗直接 400） |
| `text.format` / `text.verbosity` | 强制输出格式 / 篇幅档 | 不发 |
| `prompt_cache_key` | 显式缓存路由 | 不发 |
| `background` | 后台异步生成（OpenAI 官方） | 不发 |
| `service_tier` / `metadata` | 服务档位 / 附注 | 不发 |

usage 对象（在 `response.completed` / `response.incomplete` 事件的 `response.usage` 里，一次给全）：`input_tokens` / `output_tokens` / `total_tokens`，细节在 `input_tokens_details.cached_tokens`（缓存命中）、`output_tokens_details.reasoning_tokens`（思考 token，已含在 output 里）。

## 三、Messages：内容块与带 index 的事件序列

### 世界观：内容块

这是 Claude 原生的接口，三家里面向对象设计最彻底的：消息由**块**组成，text、image、tool_use、tool_result、thinking、redacted_thinking、document（PDF 输入）都是块，对话里的东西全是块；流也是**块的事件序列**。它也是被克隆最多的：「anthropic 兼容端点」是个熟词，deepseek、智谱都提供入口。

### 拿一个例子走一遍

同一个场景，用 Messages 写出来。骨架：

```json
POST {base_url}/messages
{
  "model": "deepseek-v4-flash",
  "system": "……",
  "max_tokens": 8192,
  "messages": [ /* 三条，下面逐条看 */ ],
  "tools": [{ "name": "read_file", "description": "……", "input_schema": {} }],
  "stream": true
}
```

`max_tokens` 必填（没有默认值）；role 只有 **user 和 assistant 两种**，system 站在顶层字段里。

**第一条，user：用户的话。**

```json
{ "role": "user", "content": [{ "type": "text", "text": "帮我读一下 main.ts" }] }
```

用户发图也是往 content 里放一个 `image` 块。在这个协议里文字、图片、工具结果平起平坐，都是块。

**第二条，assistant：模型要调工具。**

```json
{ "role": "assistant", "content": [{ "type": "tool_use", "id": "toolu_1",
    "name": "read_file", "input": { "path": "main.ts" } }] }
```

工具声明用 `input_schema`，工具入参 `input` 直接是 JSON 对象，没有「字符串」这一层。

**第三条，user：工具的结果。**

```json
{ "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "toolu_1",
    "content": [{ "type": "text", "text": "……文件内容……" }], "is_error": false }] }
```

工具结果的归宿是 **user 消息里的 `tool_result` 块**（不是独立消息），必须紧跟对应的 `tool_use`。中间插一条、或者不给结果，都是 400：`Each 'tool_use' block must have a corresponding 'tool_result' block in the next message.`；它的 `content` 可以是纯字符串，也可以是块数组，工具跑出来的截图直接放进块数组，不用拆消息。

### 流式回复：带下标的块序列

流是事件序列，**每个块带 index**。`message_start` 送上消息壳（含输入用量）；每个内容块走三步：`content_block_start`（块壳）→ `content_block_delta`（反复，按块类型分：`text_delta` 文字、`input_json_delta` 工具参数片段、`thinking_delta` 思考、`signature_delta` 签名）→ `content_block_stop`；`message_delta` 报 `stop_reason`（正常收尾 `end_turn`、截断 `max_tokens`、要调工具 `tool_use` 等）与输出用量；`message_stop` 收尾；ping 事件穿插保活（无内容，忽略即可）；异常走 `error` 事件。两处细节：工具参数的片段只带 index，收的一方要维护 index → id 的映射；**签名**是思考块的加密凭证，回传时必须一字不改地带回去（官方会验签）。

### 显式缓存、鉴权与兼容端点

显式缓存是三家里独一份。Chat 和 Responses 的缓存靠服务端按前缀字节自己认；Anthropic 要客户端**显式打点**：在块上挂 `cache_control: {"type": "ephemeral"}`，一个请求最多 4 个断点，常规打法三个：system 末尾、tools 末尾、最后一条消息（前两个覆盖不变前缀，第三个跟着对话滚动）。缓存两档：短档 `ttl: "5m"`（默认，可不写）、长档 `ttl: "1h"`（较新的模型支持）。命中按前缀匹配，命中的部分约按输入价的十分之一计费。

鉴权与版本靠两个头：`x-api-key` 和 `anthropic-version: 2023-06-01`（不是 Bearer）；实验特性用 beta 头点名；兼容端点常把版本头整个忽略。

兼容端点的三处现实：`base_url` 的 `/v1` 写法很乱（官方形态带、不少兼容端点不带，有的还把 404 包成 HTTP 200 的空壳返回）；字段会被静默忽略（`cache_control`、`tool_result.is_error` 都可能不算数）；模型名各家自己映射（deepseek 把 `claude-opus*` 映射到自家 v4 系列）。对接这一家，一切以实测为准。

### 请求字段全表

官方参数表一并列全，「我们」一列是 Wem 的字段集（出处：anthropic_client.rs 的 MessagesRequest）：

| 字段 | 干什么 | 我们 |
|---|---|---|
| `model` | 这次请求哪个模型 | 发 |
| `messages` | 对话（只有 user / assistant 两种角色） | 发 |
| `system` | 顶层系统提示（字符串或块数组） | 发（数组形态，挂缓存断点） |
| `max_tokens` | 输出上限（**必填**，无默认值） | 发 |
| `tools` | 工具声明（input_schema） | 非空才发 |
| `tool_choice` | auto / any / none / 指定工具，可带 disable_parallel_tool_use | 不发 |
| `stream` | 流式开关 | 发（true） |
| `temperature` / `top_p` / `top_k` | 采样（temperature 0~1，比 Chat 窄） | temperature 发（>0）；top_p、top_k 不发 |
| `stop_sequences` | 命中即停（返回 stop_reason=stop_sequence） | 不发 |
| `thinking` | `{"type":"enabled","budget_tokens":N}`（预算最低 1024，计入 max_tokens） | 发 |
| `output_config.effort` | 思考强度（新模型体系） | 可选 |
| `metadata.user_id` | 终端用户标识 | 不发 |
| `service_tier` | 服务档位 | 不发 |
| `betas` / `anthropic-beta` 头 | 实验特性点名 | 不发（版本头恒发） |
| `context_management` / `mcp_servers` | 服务端自动压缩 / 服务端 MCP 连接（较新的能力） | 不发 |

usage 分两处送：`message_start` 带输入侧：`input_tokens`、`cache_creation_input_tokens`、`cache_read_input_tokens`（cache_creation 还有 `ephemeral_5m_input_tokens` / `ephemeral_1h_input_tokens` 两档细分）；`message_delta` 带输出侧：`output_tokens`（思考含在内）。

解析器按整个流保存这两段用量：`message_start` 只记账，不结束生成；`message_delta` 用累计后的输入、输出发一次 `Done`；后续 `message_stop` 或兼容端点的 `[DONE]` 不再重复发终态。

## 四、放一起看

### 一张表

| 维度         | Chat Completions                                         | Responses                                                                              | Messages                                               |
| ------------ | -------------------------------------------------------- | -------------------------------------------------------------------------------------- | ------------------------------------------------------ |
| 对话怎么拆   | 扁平的角色消息（system / user / assistant / tool）       | 顶层 item：message / function_call / function_call_output / reasoning，工具条目无 role | 两条 role 的消息，内容全是块                           |
| system 放法  | messages 第一条                                          | input 首条，或`instructions` 字段                                                      | 顶层`system` 字段                                      |
| 工具调用表示 | assistant 消息的`tool_calls`，`arguments` 是 JSON 字符串 | 顶层`function_call` item，`arguments` 是 JSON 字符串                                   | 消息里的`tool_use` 块，`input` 是 JSON 对象            |
| 工具结果表示 | 独立的`role:"tool"` 消息                                 | 顶层`function_call_output` item                                                        | 消息里的`tool_result` 块（content 可含图片子块）       |
| 思考的表示   | `reasoning_content` 扩展字段（事实标准）                 | `reasoning` item（明文；或 encrypted 形态）                                            | `thinking` 块（带回传签名）                            |
| 思考回传     | 工具轮必须以`reasoning_content` 回传                     | `reasoning` item 可原样传回                                                            | 带签名的`thinking` 块原样回传                          |
| 图片怎么发   | user 消息的`image_url` 块（base64 内嵌）                | user 消息的`input_image` 块（同样内嵌）                                                | `image` 块（base64 source；`tool_result` 里也能放）    |
| 流是什么     | 一行行 delta 片段（盲拼）                                | 带类型的事件流                                                                         | 块的事件序列（带 index）                               |
| 流的收口     | `finish_reason` + usage 分块 + `[DONE]`                  | `response.completed` / `incomplete` / `failed`（官方无 `[DONE]`，deepseek 补了一个）   | `message_delta` + `message_stop`                       |
| usage 何时到 | 末尾专用分块（要`include_usage`）                        | `completed` / `incomplete` 事件里带完整对象                                            | `message_start` 带输入、`message_delta` 带输出，分两处 |
| 缓存         | 服务端自动前缀缓存（官方另有`prompt_cache_key` 显式路由） | 服务端自动前缀缓存（官方另有`prompt_cache_key` 显式路由）                              | 客户端显式打`cache_control` 断点（最多 4 个）          |
| 有状态性     | 无                                                       | 提供`store` / `previous_response_id`                                                   | 无                                                     |
| 鉴权头       | `Authorization: Bearer`                                  | `Authorization: Bearer`                                                                | `x-api-key` + `anthropic-version`                      |
| 生态位置     | 通用语，兼容端点最多                                     | 新一代，codex 与 deepseek 在推                                                         | 「anthropic 兼容」这个说法的源头                       |

### 三家的分歧只有四处

1. **对话怎么拆**：一条条带角色的消息（Chat）／一条条无角色的 item（Responses）／两条消息包着各种块（Messages）；
2. **流怎么描述变化**：盲拼的 delta（Chat）／带名字的事件（Responses）／带 index 的块事件（Messages）；
3. **工具结果放哪**：独立消息（Chat 的 `role:"tool"`）／顶层 item（Responses）／消息里的块（Messages）；
4. **缓存谁负责**：服务端猜（Chat、Responses）／客户端明说（Messages 打点）。

其余差异都是这四处的余波：字段名、收口信号、usage 出现的位置、鉴权头。

### 兼容端点是怎么来的

说「兼容某家」的端点，实现的是那份答卷的**子集加变体**：主体形状照抄，扩展字段各家自定（`reasoning_content` 就是在 Chat 这份答卷上长出来、又被多家跟随的事实标准），看不懂的字段静默忽略。所以对这个生态，**实测行为才是真标准**：对接兼容端点时到处是「以 DeepSeek 实测为准」的注脚，原因就在这里。

---

回到开头：三份答卷，回答同一个问题。记住四处分歧：对话怎么拆、流怎么描述、工具结果放哪、缓存谁负责。再看任何一家的报文都能对上号，剩下的字段名差异都是从这四处派生出来的。
