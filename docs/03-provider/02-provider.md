# 模型接入：从一次模型调用到三种 wire 协议

AgentRuntime 准备调用模型时，手里已经有三样东西：system 提示、上下文消息和工具声明。它要做的事情很具体：找到该用的模型，把请求发出去，然后持续拿回正文、思考或工具调用。

这件事麻烦在下游。OpenAI Chat Completions、OpenAI Responses 和 Anthropic Messages 对消息、工具、流式事件各有自己的形状；如果这些差异漏到 AgentRuntime，循环里的每一步都要判断“今天是哪家协议”。Provider 组件把它们收在下面，向上只保留一种调用方式和一种事件流。

```mermaid
flowchart LR
    runtime["AgentRuntime"] -->|"模型名 + stream_generation / complete_generation"| provider["Provider"]
    provider -->|"原生协议请求"| upstream["上游模型 API"]
    upstream -->|"SSE 分块"| provider
    provider -->|"Result<GenerationEvent, ProviderError>"| runtime
```

这篇按调用路径推进：先跟着一次请求走，看清 Provider 在两端各做什么；再弄清模型名如何路由到端点；然后看 Provider 暴露的调用接口，回到配置装配；最后进入三种协议的投影、流解析和错误归类。

## 一、先跟着一次调用走

从 AgentRuntime 的视角看，一次调用先查路由，再进入具体的协议客户端。路由表把模型名换成一个可调用的 Provider；协议客户端把统一消息换成上游协议要的请求，再把上游的流式分块折回统一事件。

```mermaid
sequenceDiagram
    participant R as AgentRuntime
    participant M as 模型路由
    participant P as Provider 客户端
    participant U as 上游模型 API

    R->>M: resolve_route(模型名)
    M-->>R: 实际模型名 + Provider
    R->>P: stream_generation(system, messages, tools, temperature, model, overrides)
    Note over R,P: messages 是 ContextMessage 列表<br/>stream_generation 指定流式生成方式
    P->>P: 合并端点参数与会话覆盖
    P->>P: 把统一消息投影成上游协议
    P->>U: 发送流式请求
    U-->>P: SSE 数据块
    P->>P: 解析文本、思考、工具参数与结束信号
    P-->>R: GenerationEvent
    P-->>R: GenerationEvent
    P-->>R: Done { usage }
```

请求向下走时，Provider 客户端完成四件事：

1. 用 `RequestOptions::effective` 合并端点默认值和本次请求覆盖值。
2. 把 `ContextMessage` 转换成目标协议的消息形状。
3. 把 `ToolDef` 转换成目标协议的工具声明。
4. 根据模型能力处理图片，写入鉴权头和请求级参数。

其中“投影”是把内部消息改写成目标协议要求的形状。例如同一次工具调用，Chat 要放在 assistant 消息的 `tool_calls` 里，Messages 要变成 `tool_use` 内容块；AgentRuntime 只保留一种内部表达，改写只发生在客户端内部。

响应向上走时，客户端把目标协议的流式格式折叠成 `GenerationEvent`：

| 事件 | 含义 | 上层用途 |
|---|---|---|
| `TextDelta` | 一段正文增量 | 实时显示并累积最终回答 |
| `ThinkingDelta` | 一段思考增量 | 显示思考过程，并在工具轮保留上下文 |
| `ThinkingSignature` | Anthropic 思考块签名 | 随思考块保存，下一轮原样回传 |
| `ToolCallBegin` | 一次工具调用开始 | 建立调用槽，记录 id 和工具名 |
| `ToolCallDelta` | 工具参数 JSON 的一段 | 按 id 追加到对应调用槽 |
| `ToolCallEnd` | 一次调用的参数结束 | 解析参数并执行工具 |
| `Done { usage }` | 本轮生成结束 | 计入 token 用量并收流 |

工具参数到达时通常只是半截 JSON。它可能分散在多个数据块里，甚至在协议里只携带块下标而不携带调用 id。Provider 在客户端内部维护这些映射并拼出完整参数，AgentRuntime 收到 `ToolCallEnd` 后只处理完整调用。

走完这条路径，Provider 的职责能分成两半：向下游说目标协议的语言，向上游说 AgentRuntime 的语言。接下来先看模型路由的规则，再看 Provider 暴露的调用接口，最后回到配置装配。

## 二、ModelRegistry：模型名先变成端点

时序图第一步的“模型路由”，在代码里叫 `ModelRegistry`。它是一张模型名到端点的注册表：输入会话选择的模型名，输出实际使用的模型名和对应的 Provider 客户端。它不发起请求，也不决定失败后是否换模型，只回答“这个名字交给谁处理”。

`ModelRegistry::resolve_route(model)` 返回实际使用的模型名和对应的 `Arc<dyn Provider>`。路由键使用去掉展示后缀后的规范模型名。查找分三种情况：

- 会话给出模型名时，按该名字查路由表。
- 模型名为空时，使用配置中的 `default_model`。
- 默认模型没有注册时，回退到配置中第一个注册的模型。

同一个规范模型只能注册一次。两个端点声明了同一个模型时，`from_providers` 返回错误并指出冲突的端点，避免后注册项静默覆盖前一项。模型路由只决定“请求交给谁”；调用失败后是否换模型，由 AgentRuntime 的循环决定。

## 三、Provider 向上的两个方法

路由确定后，上层依赖可以收得非常小。`Provider::stream_generation` 负责流式生成，`Provider::complete_generation` 负责一次性生成。`stream_generation` 是 agent 循环的主路径；`complete_generation` 服务压缩摘要这类只需要最终全文的调用。

```rust
pub trait Provider: Send + Sync {
    async fn stream_generation(
        &self,
        system: &str,
        messages: &[ContextMessage],
        tools: &[ToolDef],
        temperature: f32,
        model: Option<&str>,
        overrides: Option<&RequestOptions>,
    ) -> Result<GenerationEventStream, ProviderError>;

    async fn complete_generation(
        &self,
        system: &str,
        messages: &[ContextMessage],
        temperature: f32,
        model: Option<&str>,
        overrides: Option<&RequestOptions>,
    ) -> Result<String, ProviderError>;
}
```

`stream_generation` 返回 `GenerationEventStream`，其中每一项都是 `Result<GenerationEvent, ProviderError>`。建立连接时的错误通过外层 `Result` 返回；流建立之后发生的解析错误或连接中断，则作为流中的错误项交给调用方。

`complete_generation` 用于压缩摘要等只需要最终全文的调用。它没有 `tools` 参数，也不产生增量事件。

端点配置在构造 Provider 时固定，模型、温度、思考选项等单次请求参数逐次传入。因此一个 Provider 实例可以同时服务多个会话，路由表热重载后，新请求会使用新的实例。

## 四、端点配置：数据决定路由与能力

接口和路由都依赖已经装配好的对象。再往下追一步，就要回答这些对象从哪里来：每个模型端点用一组可序列化数据描述，运行时用到的端点事实放在 `ProviderInfo` 中，定义在 `wem-protocol/src/provider.rs`。

```mermaid
flowchart TB
    info["ProviderInfo"]
    info --> identity["身份<br/>id / name"]
    info --> endpoint["连接<br/>base_url / wire"]
    info --> auth["凭据<br/>api_key / env_key<br/>http_headers / env_http_headers"]
    info --> defaults["端点默认值<br/>model / max_tokens / temperature<br/>reasoning / thinking"]
    info --> models["模型目录<br/>id / vision / ctx"]
    info --> compat["兼容标志<br/>allow_empty_signature"]
```

这些字段回答的是不同问题：

| 关注点 | 字段 | 消费者 |
|---|---|---|
| 身份 | `id`、`name` | 配置重载、日志和界面展示 |
| 连接 | `base_url`、`wire` | 构造客户端和拼接请求 URL |
| 鉴权 | `api_key`、`env_key`、`http_headers`、`env_http_headers` | 请求头与模型发现 |
| 请求默认值 | `max_tokens`、`temperature`、思考选项 | `ClientConfig` 与会话请求覆盖 |
| 模型能力 | `models[].id`、`vision`、`ctx` | 路由、图片投影、压缩阈值和截断上限 |
| 已知兼容行为 | `allow_empty_signature` | Anthropic 思考块投影 |

Provider 只消费连接、鉴权、协议、模型能力和请求默认值。名称用于配置与日志展示；配置界面如何组织这些端点，不影响运行时调用路径。

### 配置怎样变成运行对象

```mermaid
flowchart LR
    json["wem.json<br/>providers"] --> info["Vec<ProviderInfo>"]
    settings["AgentSettings<br/>全局默认值"] --> build["agent::endpoints<br/>build_registry"]
    info --> build
    build --> client["ClientConfig<br/>已合并的端点参数"]
    client --> factory["provider::factory<br/>build_client(wire)"]
    factory --> provider["具体 Provider 实例"]
    info --> registry["ModelRegistry<br/>模型名 → Provider"]
    provider --> registry
    registry --> runtime["AgentRuntime"]
```

`build_registry` 在 `agent/endpoints.rs` 中把全局设置和端点局部设置合流。端点的 `max_tokens`、思考选项和请求头优先，全局 `AgentSettings` 提供缺省值。合流结果是 `ClientConfig`：

```text
api_key
base_url
model
max_tokens
headers
options
vision_models
allow_empty_signature
```

`build_client(wire, ClientConfig)` 再按 `WireApi` 选择 Chat、Responses 或 Anthropic Messages 客户端。Provider 模块从拿到 `ClientConfig` 开始，产品配置的读取、默认值合流和热重载留在装配层。

## 五、三种 wire 协议怎样实现

装配层只决定把请求交给哪个客户端；真正开始说上游协议，是在进入客户端之后。三个客户端共享 `Provider` 接口和事件类型，分别实现请求投影与流式解析。

先看它们对应的请求路径，再看同一份内部消息在三种协议里的不同落点。

| 客户端 | `WireApi` | 请求路径 | 主要使用场景 |
|---|---|---|---|
| `ChatClient` | `Chat` | `POST {base_url}/chat/completions` | OpenAI Chat 兼容服务、GLM、Kimi、Qwen、Ollama |
| `ResponsesClient` | `Responses` | `POST {base_url}/responses` | OpenAI Responses、DeepSeek Responses |
| `AnthropicClient` | `AnthropicMessages` | `POST {base_url}/messages` 或 `/v1/messages` | Anthropic 官方和 Messages 兼容服务 |

同一份内部消息在不同协议中会变成不同形状：

| 内容 | Chat | Responses | Messages |
|---|---|---|---|
| system | `messages` 首条 | `instructions` 或顶层消息 | 顶层 `system` |
| 工具调用 | assistant 的 `tool_calls` | 独立的 `function_call` item | `tool_use` 内容块 |
| 工具结果 | `role: "tool"` 消息 | `function_call_output` item | `tool_result` 内容块 |
| 思考回传 | `reasoning_content` 等扩展字段 | `reasoning` item | 带签名的 `thinking` 块 |
| 流结束 | `finish_reason`、usage、`[DONE]` | 带类型的事件 | `message_delta`、`message_stop` |

### 工具参数与图片都在客户端收口

表里的差异还只是静态形状。流式响应里最容易被拆碎的是工具参数：Chat 的后续片块可能只带 `index`，Responses 使用事件自身的 `item_id`，Messages 的 `input_json_delta` 只带内容块下标。拼接由对应客户端完成，客户端在内部把下标映射回调用 id，再持续写出 `ToolCallDelta`。

图片在内部消息里保存路径，投影时由共享的物化逻辑读取、编码并按需缩放。模型能力通过 `models[].vision` 声明：

- 支持图片的模型收到协议规定的图片块。
- 不在 `vision_models` 中的模型收到 `[image omitted]` 占位文字。
- 文件已经无法读取时收到 `[image unavailable]` 占位文字。

物化结果按“路径 + 修改时间”缓存，避免每轮请求重复读取和编码历史图片。原始图片超过 3.75 MB 时会先缩到最长边 1568 px，再编码为 PNG。

### 协议差异尽量由运行时信号判断

Provider 中的协议差异按优先级分为三类：

1. 协议本身已经给出足够信号，就直接按信号处理。例如流式响应先检查 `content-type`，避免把 HTTP 200 的空壳错误当成正常 SSE。
2. 某个协议存在稳定差异，就在对应的共享客户端中处理。例如 Anthropic 模型的列表接口会尝试带 `/v1` 和不带 `/v1` 的候选路径。
3. 服务端行为无法从响应中判断，才增加显式配置。例如 `allow_empty_signature` 控制无签名思考块按空签名回传，还是降级成普通文本。

现有特殊处理集中在三个客户端和 `discovery.rs` 中，包括缺少 usage、用户自设 `Authorization`、端点拒绝 `cache_control`、空模型列表，以及 Anthropic 对无签名思考块的拒绝。

这些处理只针对 wire 协议中可识别、可测试的行为。端点差异由 `ProviderInfo` 表达，协议客户端只按 `WireApi` 分发。

## 六、错误与重试由谁负责

请求能发出去不代表调用一定成功。失败可能发生在建立连接时、收到非 2xx 响应时，也可能发生在读取流的过程中。Provider 先把这些网络和协议层面的失败归类为 `ProviderError`：

| 错误 | 含义 | 后续处置 |
|---|---|---|
| `Network` | 建立连接或读取响应流时发生传输失败 | 可重试 |
| `Api { status, message }` | 非 2xx 响应 | 5xx 可重试，4xx 通常需要修正配置或请求 |
| `RateLimited` | 429 限流 | 优先按 `Retry-After` 等待；缺失时指数退避 |
| `ContextTooLong` | 报文明确表示上下文超长 | 交给 AgentRuntime 压缩后重发 |
| `Serialization` | 响应对象无法按预期反序列化 | 通常停止本轮 |
| `StreamParse` | SSE 数据块无法解析 | 通常停止本轮 |

`api_error` 统一构造 API 错误。401/403 会附带凭据检查提示；400/413 只有在状态码和超长关键词同时命中时才归为 `ContextTooLong`，避免把所有 400 都误判成上下文问题。`response_retry_after` 读取标准 `Retry-After` 响应头，`rate_limit_error` 同时支持秒数和 HTTP 日期。

```mermaid
flowchart TD
    fail["ProviderError"] --> retryable{"可按同一请求重试？"}
    retryable -->|"Network / 5xx / 429"| retry["AgentRuntime 调用 retry"]
    retry --> same["重新发起请求"]
    retryable -->|"ContextTooLong"| compact["压缩上下文<br/>重新组装请求"]
    compact --> same
    retryable -->|"401 / 403 / 序列化 / 解析"| stop["结束本轮并报告具体原因"]
    same --> result["成功则继续消费 GenerationEvent"]
```

`ProviderError` 只描述失败，重试次数、退避时间、是否切换备选模型以及压缩多少上下文，由 AgentRuntime 决定。`provider/retry.rs` 提供共享的 `RetryPolicy` 和退避算法，实际的调用包装发生在 `loop_runner`。

流已经产生正文后再中断时，Provider 以错误项结束该流；AgentRuntime 保留已经收到的事件内容，并把本轮收束为可恢复错误，避免重复输出。

## 七、接入一个模型端点

看清三层分工后，接入新端点就有两条路径。如果新端点属于现有三种协议，改动只发生在配置：

1. 填写 `id`、`name` 和 `base_url`。
2. 选择 `wire`，确定请求路径与消息投影格式。
3. 选择凭据来源：`api_key` 或 `env_key`；需要自定义鉴权时填写请求头。
4. 声明可用模型，并为每个模型填写 `vision`、`ctx` 等能力。
5. 设置端点默认模型、输出上限和思考选项。
6. 调用模型发现接口确认地址和凭据，再用一次真实对话验证流式正文；涉及工具时再验证思考回传和工具参数拼接。

如果端点使用第四种请求协议，需要改动三个位置：

1. 在 `WireApi` 中增加协议值。
2. 实现一个满足 `Provider` 的客户端，负责请求投影、流式解析和错误映射。
3. 在 `build_client` 的分发中注册新客户端。

AgentRuntime、会话、工具执行和模型路由继续使用原有接口。

## 八、组件边界

最后把整条链路放回系统里，Provider 的位置会更清楚。

```mermaid
flowchart LR
    config["daemon<br/>读取与热重载配置"] --> assembly["core::agent::endpoints<br/>合流与装配"]
    protocol["wem-protocol<br/>消息、工具、端点配置"]
    assembly --> provider["provider<br/>路由、请求投影、流解析"]
    provider --> upstream["模型服务"]
    runtime["AgentRuntime<br/>会话历史、工具执行、压缩与重试"] --> provider
    provider --> protocol
    assembly --> protocol
```

Provider 的输入是已经构造好的 `ClientConfig` 和单次请求参数，输出是 `GenerationEvent` 或 `ProviderError`。会话历史、模型回退、压缩策略、工具审批和事件持久化分别由 AgentRuntime 与更上层的会话对象管理。

这层依赖 `wem-protocol` 的消息和配置类型；具体协议实现集中在三个客户端文件中，外部只需要通过 `ModelRegistry` 和 `Provider` 调用模型。
