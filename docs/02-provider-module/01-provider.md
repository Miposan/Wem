# 02 · provider：怎么接上各种模型服务商 —— 从三家方言到一种事件

上层（agent 循环、压缩摘要、上下文管理器）只想知道一件事：**「调一下某个模型，把它的回答流式拿回来」**。就这一句话，落到下面要应付的却是三家官方协议（OpenAI Chat、OpenAI Responses、Anthropic Messages）各不相同的消息形状、流式分块、思考格式、鉴权头和错误报文，外加一群「声称兼容某家」的服务商和各自的怪癖——差异如果往上漏，agent 循环就得为每家写一套逻辑。

provider 这一层的全部工作就是把它们挡在下面：出去的是统一的调用，回来的是统一的事件流，**让一堆服务商长成同一个样子**。这一篇就拆这一层：三家方言是怎么收成一种语言的？要接一个新服务商、甚至一个全新协议，需要做什么？

## 一、问题：同一件事，三家三种说法

先说清楚差异到底有多大。看一个最小的例子。

用户说「帮我读一下 main.ts」，模型调了 `file_read`，结果回来了。要把**这一条工具结果**发给模型，三家要求的长相完全不同：

**Chat**——一条独立消息，角色是 `tool`，内容是字符串：

```json
{ "role": "tool", "tool_call_id": "call_1", "content": "……文件内容……" }
```

**Responses**——顶层 item，没有角色这个概念：

```json
{ "type": "function_call_output", "call_id": "call_1", "output": "……文件内容……" }
```

**Anthropic**——包进一条 user 消息的块里：

```json
{ "role": "user", "content": [{ "type": "tool_result", "tool_use_id": "call_1",
  "content": [{ "type": "text", "text": "……文件内容……" }], "is_error": false }] }
```

**连一条工具结果都有三种写法。** 而它只是六个差异点里的一个：

| 差异点           | Chat                                                                                   | Responses                                                                 | Anthropic                                                                                    |
| ---------------- | -------------------------------------------------------------------------------------- | ------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------- |
| system           | messages 第一条                                                                        | input 第一条                                                              | 顶层`system` 字段（打缓存断点时用块数组形态）                                              |
| 工具结果         | `role:"tool"`，content 是字符串                                                      | 顶层`function_call_output` item；is_error 时 output 加 `Error: ` 前缀 | `tool_result` 块，content 原生支持子块数组                                                 |
| 思考回传         | assistant 消息顶层`reasoning_content` 字段（glm/deepseek/kimi 的事实标准）           | 独立`reasoning` item，明文                                              | 带签名的原样回传（签名随流捕获、随消息落盘）；无签名的默认转成普通文本块（内容不丢）；端点标了 `allow_empty_signature` 的按空签名形态保留 |
| 思考参数         | `reasoning_effort` + `thinking:{type:enabled/disabled}`                            | `reasoning.effort`（无开关，effort 即开关）                             | `thinking:{type:enabled,budget_tokens}`（默认开、预算默认 4096）+ `output_config.effort` |
| 输出上限字段     | `max_tokens` 与 `max_completion_tokens` 同时发（o1/o3 只认后者，其余忽略未知字段） | `max_output_tokens`                                                     | `max_tokens`                                                                               |
| 缓存断点         | 无（吃服务端自动前缀缓存）                                                             | 无（同上）                                                                | `cache_control` 三段：system 尾、tools 尾、最后一条消息的最后一个块                        |

表外还有一个共同的麻烦：**工具调用的参数是跨好几个数据块拼起来的 JSON 字符串**，拼到一半的片段是半截 JSON，谁都不认识——拼接必须有人做，而且必须只做一遍。

问题到这里就清楚了：agent 循环手里只有一个 `stream()` 调用，它不可能为每家写一套逻辑。**那它怎么应付这么多差异？**

## 二、解法：一个接口、一组事件、三个翻译器

直觉的答案是把所有服务商包成一样——输入相同、输出相同。provider 就是这么做的，拆成三个角色，各管一段：

- **路由**：拿模型名查表，找到该找哪个端点；
- **协议**：约定出去什么、回来什么——不管中间谁在干活；
- **翻译器**：真正干活的三个客户端，每个精通一家的方言。

先用一张图把三者摆开，再逐层拆：

```
上层 ── stream(上下文) ──▶ ModelRegistry 查表 ──▶ 翻译器（三选一）
  ▲                                                │
  └──────────── StreamEvent（统一事件）◀───────────┘
        翻译器内部：请求翻译往下（统一调用 → 那家方言）
                    响应收口往上（那家的流 → 统一事件）
```

### 第一层·路由：模型名到端点

`ModelRegistry`（registry.rs）就是一张哈希表：**模型名 → （客户端实例, 端点描述）**。职责四条：

- **路由**：`resolve_route(模型名)` 找到对应客户端，顺带处理空名回退默认模型；错误文案统一在这一处出（loop、手动压缩、切模型三个调用方共用，不各写一份）；
- **默认模型**：配置里写的 `default_model`；名字不在任何端点的模型列表里时，回退到第一个已注册模型（配置写得拧巴也不报错）；
- **窗口查询**：`context_window(模型名)` 返回模型声明的 `ctx`（按归一化名匹配）；
- **列举**：`list_models`（`/model` 命令用）、`provider_count`（重载摘要用）。

注册表放在读写锁里，重建时原地换一份；每一步组装上下文前都重新解析路由——所以改完配置，下一次模型调用就用新的。

### 第二层·协议：一个接口、一组事件、六类错误

三样东西把「外面」定死。

**接口只有两个方法**（types.rs）：

```rust
#[async_trait]
pub trait Provider: Send + Sync {
    /// 流式调用：对话主路径。返回的流逐个吐 StreamEvent
    async fn stream(
        &self,
        system: &str,                        // system 段（组装产物）
        messages: &[ContextMessage],         // 待发消息（角色已定、来源已剥）
        tools: &[ToolDef],                   // 这次可用的工具声明
        temperature: f32,                    // agent 层全局温度（端点覆盖优先于它）
        model: Option<&str>,                 // 本次模型（None/空 = 端点默认）
        overrides: Option<&RequestOptions>,  // 会话级覆盖（思考档等）
    ) -> Result<StreamResult, ProviderError>;

    /// 非流式调用：压缩摘要用，一次性返回全文
    async fn complete(
        &self,
        system: &str,
        messages: &[ContextMessage],
        temperature: f32,
        model: Option<&str>,
        overrides: Option<&RequestOptions>,
    ) -> Result<String, ProviderError>;
}
```

两个结构性约定：

- **客户端不持有会话状态**：端点级参数（key、地址、默认值）在构造时定死；会话级参数（模型、温度、思考档）每次调用传入。所以同一个客户端服务所有会话，重建注册表就够了。
- **三级配置的汇合点在 `wem-protocol/src/provider.rs` 的 `RequestOptions::effective`**：端点选项 + 会话覆盖合成实际请求选项，三个客户端的入口统一调它，合流逻辑不散进各客户端。

**事件只有六种**——你不用记住它们，理解模式就行：模型回复的内容分三类（正文、思考、工具调用）；文字和思考是纯增量，来一段算一段；工具调用才有「开始 → 参数片段 → 收口」三段；最后加一个结束信号。

| 事件               | 含义                                         | 谁消费                                    |
| ------------------ | -------------------------------------------- | ----------------------------------------- |
| `TextDelta`      | 一段正文                                     | UI 实时渲染 + 累进回复                    |
| `ThinkingDelta`  | 一段思考                                     | UI 思考块；工具轮要回传（各家方式见上文） |
| `ToolCallBegin`  | 一次工具调用开始（带 id 与工具名）           | loop 按 id 建槽                           |
| `ToolCallDelta`  | 参数 JSON 的一个片段（带 id）                | loop 按 id 追加拼接                       |
| `ToolCallEnd`    | 参数拼完；Chat 的收口事件 id 为空 = 全部收口 | loop 收槽                                 |
| `Done { usage }` | 这次生成结束；循环收到第一个即收流           | 计量与统计                                |

**错误六类**，每类附一条「值不值得重试」：

| 变体                               | 触发场景                     | 可重试                                   |
| ---------------------------------- | ---------------------------- | ---------------------------------------- |
| `Network`                        | 连接/传输错误                | 是                                       |
| `Api { status, message }`        | 非 2xx（429 除外）           | 5xx 是，4xx 否                           |
| `RateLimited { retry_after_ms }` | 429                          | 是（有建议按建议等）                     |
| `ContextTooLong`                 | 400/413 且报文命中超长关键词 | 否——交循环层「填账 + 压缩 + 重发一次」 |
| `Serialization`                  | 响应体不是预期 JSON          | 否                                       |
| `StreamParse`                    | SSE 块解析失败               | 否                                       |

错误统一由 `api_error()` 构造，顺带两件加工：401/403 在原始报文后补一句怎么修（检查 key 或环境变量）；400/413 的报文若命中超长关键词表（`prompt is too long` / `context_length_exceeded` / `maximum context length` 等），归成 `ContextTooLong`——识别用「状态码 + 关键词」两道，普通 400 不误判。

### 第三层·翻译器：三家方言收在三个文件里

| 客户端               | 对接的协议              | 请求打到哪                                                       | 谁在用                                     |
| -------------------- | ----------------------- | ---------------------------------------------------------------- | ------------------------------------------ |
| `chat_client`      | OpenAI Chat Completions | `POST {base_url}/chat/completions`                             | glm、kimi、qwen、ollama 等一大半           |
| `responses_client` | OpenAI Responses        | `POST {base_url}/responses`                                    | DeepSeek 默认                              |
| `anthropic_client` | Anthropic Messages      | `POST {base_url}/messages`（兼容端点有 `/v1/messages` 候选） | Claude 官方，以及各家兼容 Anthropic 的端点 |

三个客户端看起来像「同一种东西的三个副本」，实际是对三家官方 API 的**兼容层**——每家的小脾气全在各自文件里被吸收。一个重要的校准基准：**遇到「标准该怎么实现」有分歧时，以 DeepSeek 的实测行为为准**——它是我们最主要的使用对象，它的行为就是实际要对齐的目标。

翻译器不收配置——它由外部构造好送进来：`build_client(wire, ClientConfig)`，`wire` 决定造哪个客户端，`ClientConfig` 是一个端点的全部构造参数：

| 字段              | 是什么                                                                 |
| ----------------- | ---------------------------------------------------------------------- |
| `api_key`       | key；空 = 本地无鉴权的端点                                             |
| `base_url`      | API 根地址                                                             |
| `model`         | 端点默认模型（调用方没传模型时用它）                                   |
| `max_tokens`    | 输出上限                                                               |
| `headers`       | 额外 HTTP 头（其中带 Authorization = 用户接管鉴权）                    |
| `options`       | 请求选项：思考强度 / 开关 / 预算 / 温度（`RequestOptions`）          |
| `vision_models` | vision 模型集合（归一化后）；不在集合内的模型投影时图片降级文字        |

路由表同理：`ModelRegistry::from_providers(端点列表, 默认模型)`，列表里每项是（客户端实例, 它的 `ProviderInfo`）。`ProviderInfo` 是端点描述的**数据契约**（地址、协议、密钥来源、默认值、模型条目……，定义在 `wem-protocol/src/provider.rs`）——产品要序列化它、配置界面要编辑它，模块只消费它。这些参数从哪来、怎么合流，是产品侧装配的事（见「这层的边界」一节）；这层从「已经定好的参数」开始。

### 把一次调用从头走一遍

1. **上层来调用**——agent 循环拿着组装好的上下文（system、消息、工具声明）调 `Provider::stream`，它只认这一个接口；
2. **模型名定端点**——`ModelRegistry` 把模型名解析成某个端点的客户端实例；
3. **翻译请求体**——客户端按方言把统一调用翻译成那一家协议的请求形状；
4. **发请求、读流**——请求发出，SSE 逐块解析，各家流式形状的差异在各自的解析器里被吃掉；
5. **统一事件回流**——解析结果收敛成 `StreamEvent` 交回上层：文本与思考直接广播，工具调用参数按 id 建槽拼接，`Done` 供计量；
6. **出错两条岔路**——建立阶段的网络 / 5xx / 429 错误走重试；报文说「上下文超长」的交回循环层，填账、压缩、重发一次。

## 三、收流：三家吐出来的东西怎么变成同一种

请求方向的翻译在各家的 `convert_messages` 里（上面那张差异表就是它的工作清单）。响应方向是另一半，也更见功夫——三家的流式形状完全不同，收成同一组事件靠三个各有状态的解析器。

### Chat：难点在并行工具调用

SSE 分块在 `choices[].delta` 里。真正难缠的是并行工具调用——看一段真实到达的序列（逐字取自 `chat_client.rs` 里的测试 `parallel_tool_calls_routed_by_index`）：

```text
{"choices":[{"delta":{"tool_calls":[
    {"index":0,"id":"call_a","function":{"name":"file_read","arguments":""}},
    {"index":1,"id":"call_b","function":{"name":"grep","arguments":""}}]}}]}
{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"pa"}}]}}]}
{"choices":[{"delta":{"tool_calls":[{"index":1,"function":{"arguments":"{\"q\""}}]}}]}
```

| 到达的 chunk                   | 解析成什么                                                                |
| ------------------------------ | ------------------------------------------------------------------------- |
| 首块（带 id 与 name）          | `ToolCallBegin`——解析器（`ChatStreamParser`）顺手记下 index → id   |
| 后续参数片段（只带 index）     | `ToolCallDelta`——查表补上 id，deepseek 恒并行也不串槽                 |
| `finish_reason:"tool_calls"` | `ToolCallEnd`，id 为空 = 全部收口                                       |
| `usage` 块 / `[DONE]`      | `Done`——个别端点不回 usage，`[DONE]` 兜底出一个空 usage 的 `Done` |

`id` 只在每个调用的首块出现一次、参数片段交错到达，这就是必须维护 index → id 映射的原因。

### Responses：一串自带类型的事件

`output_item.added/done`（`item.type == function_call`）对应工具调用的起止；`function_call_arguments.delta` 按 `item_id` 分槽；正文和思考都在 `delta` 字段（`reasoning_text.delta` / `output_text.delta`）；`response.completed` 与 `response.incomplete` 都带完整 usage 对象；`response.failed` 转成错误；没有 `[DONE]`。

### Anthropic：按块下标走的序列

`content_block_start/delta/stop` 事件序列，按顶层 index 标识块——解析器（`AnthropicStreamParser`）维护 `index → tool_use id` 映射，`input_json_delta` 才能带对 id；`signature_delta` 捕获为思考签名（随消息落盘、回传时原样带回）；`message_delta` 出 `Done`（带输出用量），`message_stop` 兜底出 `Done`；`error` 事件转成错误。这条线目前只取到输出用量，`message_start` 里的输入用量没有取——用量统计与校准锚点吃不到输入部分。

### 兼容端点的兜底

两个候选端点（带/不带 `/v1`）也在这层兜：流式请求看 `content-type` 判「HTTP 200 的 404 壳」（智谱的形态），非流式读 body 判；端点若因严格 schema 拒绝 `cache_control`（400 且报文提到该字段），去掉断点重发一次——缓存是优化不是依赖。

一个共同点：**工具调用参数跨好几个 delta 拼起来，拼接在这层做**。参数被截断的防御（parse 失败的调用判错回传、让模型重发）在循环层，不在这层。

## 四、怎么用：调一次模型、接一个新端点

### 场景一：调一次模型

上层拿到的永远是一个实例加一串事件：

1. 模型名从会话配置来，`resolve_route` 查表拿到客户端实例；
2. 组装好的上下文交 `stream()`；
3. 回来的事件三路消费——**正文与思考直接广播给界面，工具调用按 id 建槽拼参数，`Done` 交计量**；
4. 循环全程不知道底层是哪家；换模型、换服务商，上层一行不改。

（压缩摘要那条路走 `complete()`，一次性拿全文，不走流。）

### 场景二：接一个新端点

**① 先判三条，都过再接**：

| 要求                     | 怎么看                                               | 不满足怎么办                                                     |
| ------------------------ | ---------------------------------------------------- | ---------------------------------------------------------------- |
| 请求形态属于三种协议之一 | 对照上面的差异表看网关怎么映射                       | 网关改不了就不支持——没有第四种客户端                           |
| 支持 SSE 流式            | 带`stream: true` 打一次，看是否持续出 `data:` 帧 | 只给非流式形态的端点接不了对话                                   |
| 鉴权能按配置给           | 拉取模型列表成功，即地址与鉴权都对                   | 非`Bearer` 形态的用 `http_headers` 带 `Authorization` 接管 |

**② 声明它有哪些模型、各自什么能力。** 每个模型条目可以声明两条能力，它们决定这层和上层的两处行为：

- **`vision`**：这个模型能不能看图。声明过的模型进一个 `vision_models` 集合（构造客户端时传入），投影时按归一化后的模型名匹配：命中的把图片正常投影（三家的形状见「图片」一节）；没命中的**降级成一段文字占位**——给不支持图片的模型发图会直接 400，宁可降级也不要报错。代价是模型真的看不到图，只能凭占位文字判断，碰上以图为主的问题（截图、报错画面）回答会明显变差——这是一次知情的降级。
- **`ctx`**：这个模型能吃多长的上下文（token 数）。上层的**压缩阈值**（窗口 × 0.85）和 **tool result 的截断上限**都按它算——模型之间的窗口差异巨大（128k 到 1M），写死一个默认值要么偏乐观、要么浪费。窗口是**模型**的属性、不是**会话**的属性，所以每一步组装上下文之前都要重新解析（循环里的 `set_window_for_model`），切换模型时窗口跟着变；注册表按 `ctx` 声明回答窗口查询。

模型名在展示时可能带一个标注后缀（比如 `deepseek-v4[1M]`），`normalize_model` 在请求前把它剥掉——API 只认纯名字，DeepSeek 的 Responses 端点带上标注直接 400；能力查询同样按剥离后的形态比对。

**③ 拉取一次，顺手验通。** 新端点的地址和 key 填对了没有，不用猜：`discovery.rs` 的 `fetch_model_list` 调 `GET {base_url}/models`（返回形状 `{"data":[{"id":...}]}`，OpenAI 兼容端点和 Anthropic 的列表端点同形）。**拉取成功就说明地址和 key 都配对了**——等于顺手做了一次连接测试；失败返回人话错误（401 附「检查 API key」，连接失败附「检查地址和网络」）。列表端点同样有两个候选、同样吃上一节那个空壳兜底。

**④ 如果它不属于现有三种协议**——那就写第四个客户端，三步：

1. 在协议枚举里加一个 wire 值（`wem-protocol/src/provider.rs` 的 `WireApi`）；
2. 写一个实现 `Provider` trait 的客户端——一半是请求翻译（`convert_messages` 那类），一半是流式收口（一个带状态的解析器）；
3. 在 `build_client` 的分发里加一支。

**上层一行不用改。** 事件、压缩、会话——全部自动适配。代码里没有任何服务商表：属于现有三种协议的，加服务商不碰这层代码。

## 五、两件工程细节：图片与重试

### 图片：路径进、字节出，中间三道保险

消息块里只存文件路径（见 [03-session/message-model.md](../03-session/message-model.md)），读取与编码在投影时做，实现在 `provider/types.rs`，三家客户端共用：

- **物化**：读文件 → base64；结果按（路径, mtime）缓存，条目上限 64、超限全清——历史里的图片每一次请求都会重发，不缓存每步就重复一次磁盘读加一次 MB 级编码；
- **缩限**：原始字节超 3.75MB（base64 膨胀后约 5MB，Anthropic 的载荷上限）先缩到长边 1568px、重编码为 PNG，在投影层解决掉，不让模型收到一句「自己想办法压缩」；
- **降级**：物化失败（文件删了/移了）输出 `[image unavailable]` 文字占位；非 vision 模型输出 `[image omitted]` 占位——两种情况都不静默丢图。

三家的投影形状：

| 协议      | 形状                                                                                                              |
| --------- | ----------------------------------------------------------------------------------------------------------------- |
| Chat      | user 消息 +`{"type":"image_url","image_url":{"url":"data:{mime};base64,…"}}`                                   |
| Responses | user 消息 +`{"type":"input_image","image_url":"data:…"}`                                                       |
| Anthropic | `{"type":"image","source":{"type":"base64","media_type":…,"data":…}}`（user 消息与 tool_result 子块两处通用） |

一个协议细节值得单记：Chat 与 Responses 都要求工具结果**紧邻**在对应的工具调用之后，中间插不进别的消息。所以工具结果里带的图片要**推迟**到这一批全部工具消息发完之后，再作为相邻 user 消息发出——这不变量在 `convert_messages` 里显式维护，多工具批次必踩这条。

### 重试：哪些错值得再试一次

重试策略在 `retry.rs`，是个通用的 `RetryPolicy`：默认最多重试 3 次（不含首次）、基数 1 秒指数退避、上限 30 秒。哪些错误值得重试由 `Retryable` trait 声明（当前唯一实现是 `ProviderError`，判定表在「第二层·协议」一节）：

- 服务端给了建议等待（429 的 retry-after）就按建议等、钳到上限；否则指数退避；
- 两种等待都加 ±20% 抖动，防多会话同时重试的尖峰；
- **建立阶段**（请求发出到流建立）用 `retry()` 包装重试；**流内中断**的重试在循环层，复用同一退避口径（`backoff`）；
- 流断且已有产出不重放——保全已生成内容、轮次以可恢复错误收尾（见 [05-resilience.md](../04-agent-runtime/05-resilience.md)）。

## 六、兼容账本

各家「OpenAI 兼容」端点之间的差异（不回 usage、接管鉴权头、流式细节）目前散在各个客户端的 `if` 分支里；三个客户端之间还各有一份小重复（HTTP 构造、`auth_req`、温度合流各写了一遍）。规划是以后一起收拢成一个「按服务商区分的兼容结构」（Pi 的做法：在模型上显式声明 `compat`）——等下次真被某个新怪癖坑到了顺手做，现在专门做一遍是过度设计。

已经吸收进代码的怪癖登记在这张表里，它就是将来那次收拢的清单：

| 症状                                      | 静默还是报错       | 处置                                                          | 落在哪                  |
| ----------------------------------------- | ------------------ | ------------------------------------------------------------- | ----------------------- |
| 端点不回 usage                            | 静默（用量缺一块） | `[DONE]` 兜底出一个空 usage 的 `Done`                     | chat_client 收口处      |
| 用户自设`Authorization`（Azure 等）     | 静默接管           | 视为用户接管鉴权，不再自动加`Bearer`（`has_custom_auth`） | chat_client             |
| 严格 schema 的端点拒收`cache_control`   | 显式 400           | 去掉断点重发一次                                              | anthropic_client        |
| 兼容端点列表返回空壳（HTTP 200、data 空） | 静默               | 退回带`/v1` 的候选重试                                      | discovery.rs            |
| 真 Anthropic 拒收无签名 thinking 块（跨协议切换、断流保全会产生） | 显式 400 | 投影时把无签名块转成普通文本（标了 `allow_empty_signature` 的端点按空签名形态回传） | anthropic_client 的投影 |

DeepSeek 的 Anthropic 端点另有一页行为注记（模型名自动映射 claude-\* → v4 系列、图片与 document 输入不支持、`cache_control` 与 `is_error` 被忽略等），写在 `anthropic_client.rs` 的文件头。Windows 上 PowerShell 的默认 shell 与强制 UTF-8 是同一类兼容活，但住在 `shell_ops`，不进这张表。

## 七、这层的边界

作为基础模块，这层的依赖面刻意收得很窄：

- **出向只依赖协议层**。所有文件只 import `wem_protocol`（ProviderInfo / WireApi / RequestOptions / 消息类型 / normalize_model）。它不知道 session、loop、context、tools 的存在，也不认识产品配置（配置文件和 `AgentSettings`）——零反向引用。
- **入向只暴露接口与值类型**。上层用到的是 `Provider` trait、`ModelRegistry`、`StreamEvent`、`ProviderError`、`ToolDef`、`build_client`；具体客户端只在 `factory.rs` 一处实例化。测试（含 e2e 场景测试）用 mock 实现 trait，不需要网络。
- **数据方向单向**。端点参数进客户端的构造函数，会话参数进方法调用；协议细节（SSE 形状、字段名、收口方式）全部烂在各自的客户端文件里，循环只认 `StreamEvent`。

产品配置的读取与合流不在这层：合流在 core 的 `agent/endpoints.rs`（把产品配置变成上面两个入口的输入），文件读取与热重载在 daemon（见 [08-daemon/03-config.md](../08-daemon/03-config.md)）；provider 从拿到 `ClientConfig` 与 `ProviderInfo` 开始。

两处位置说明：`ToolDef`（工具声明发给模型的形状）放在这层而不是工具层——它是「发给模型的形状」，工具层构造它、客户端消费它，放这里依赖方向是工具层 → provider，反过来会错；`retry.rs` 虽是通用形状，但 `Retryable` 当前只有 `ProviderError` 一个实现、消费方是循环层，暂住这里，真要再长出第二个实现时再议搬家。

## 八、回到那句话

回到开头：「调一下某个模型，把它的回答流式拿回来」。这句话在这层的实现走完是这样：

```
上层：resolve_route(模型名) → stream(上下文) ──▶ 翻译器 ──▶ 那家 API
  ▲                                                │
  └────────── StreamEvent（统一事件）◀─────────────┘
```

**上层看到的只有最外面这一圈。** 三家方言的翻译、流式收口、错误分类、参数拼接，全部封在三个客户端文件里——这就是这一层的全部意义。

### 设计精华

三条值得带走：

**1. 协议 > 实现。** 这层没有给三个客户端抽一个公共父类，定义的是两件更简单的东西：一个函数签名（`Provider` trait）和一组事件（`StreamEvent`）。为什么不抽父类？因为三家几乎没有共同代码——连「工具结果怎么放」都各不相同（第一节那张表）。约定「输入什么、输出什么」，比约定「怎么实现」便宜得多。

**2. 兼容层以实测为准。** 各家「声称兼容」的端点和官方并不一致，标准答案不总成立。这层的校准基准是 DeepSeek；每个被实测揪出来的怪癖进兼容账本，并标明它是「静默」还是「报错」——静默的怪癖最难查，改了相关行为必须重测。

**3. 注入式构造、语义统一。** 翻译器不收配置：端点参数构造时定死，会话参数逐次传入（客户端不持有会话状态）；窗口、思考档这些「语义」统一成一种说法，投影到各家方言是翻译器自己的事。这层的出向依赖因此只剩协议层。

### 代码索引

| 文件 | 里面有什么 |
|---|---|
| `provider/types.rs` | `Provider` trait、`StreamEvent`、`ProviderError`、`ClientConfig`、图片物化（`read_image_data`） |
| `provider/factory.rs` | `build_client`（wire → 客户端实例） |
| `provider/registry.rs` | `ModelRegistry`（路由、默认模型、窗口查询） |
| `provider/discovery.rs` | `fetch_model_list`（模型列表与连接测试） |
| `provider/retry.rs` | `RetryPolicy`、`Retryable` |
| `provider/chat_client.rs` / `responses_client.rs` / `anthropic_client.rs` | 三个翻译器：请求翻译 + 流式收口 |
| `wem-protocol/src/provider.rs` | `ProviderInfo` / `WireApi` / `ModelInfo` / `normalize_model`（端点描述的数据契约） |
