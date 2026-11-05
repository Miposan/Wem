# 模型接入：上层怎样配置、路由和调用

用户在对话框里选择 `deepseek-v4-flash`，输入“帮我修一下这个报错”，然后点击发送。屏幕上会逐字出现回答；如果模型决定读取文件，中间还会出现一次工具调用。

这段过程背后有四步：

1. daemon 从 `wem.json` 找到 `deepseek-v4-flash` 属于哪个模型服务；
2. 读取这个服务的地址、密钥和请求格式；
3. 带上当前对话和可用工具，向服务发起请求；
4. 接收正文、思考和工具调用，交给 AgentRuntime 继续处理。

真正与模型服务通信的是 `Provider`，它负责第 3～4 步；第 1～2 步由 daemon 读取并装配配置完成。`Provider` 不保存会话历史，每次调用都由 AgentRuntime 把当前上下文传进来；它也不决定失败后是否重试，重试策略仍由 AgentRuntime 负责。

```mermaid
flowchart LR
    user["用户选择模型并发送消息"] --> client["TUI / Web / VSCode"]
    client --> daemon["daemon"]
    daemon --> config["从 wem.json 读取服务地址、密钥和协议"]
    config --> assembly["合流全局配置和端点配置"]
    assembly --> registry["ModelRegistry 查出模型对应的 Provider"]
    assembly --> provider["Provider 按服务要求生成请求"]
    registry --> runtime["AgentRuntime 带上对话和工具"]
    runtime --> provider
    provider -->|"HTTP / SSE"| upstream["模型 API"]
    upstream -->|"SSE / JSON"| provider
    provider -->|"转换后的正文、思考、工具调用"| runtime
```

这里有四个名字需要分清：

- `ProviderConfig` 是构造 Provider 时传入的端点参数；
- `GenerationOptions` 是单次生成使用的温度、思考强度等选项；
- `Provider` 是统一生成接口，`ChatClient` 等类型是它的具体 wire 实现；
- `ModelRegistry` 保存“模型名对应哪个 Provider”的关系。

下文先写端点配置，再看它怎样变成 `ProviderConfig`、`Provider` 和 `ModelRegistry`，最后说明怎样调用。

## 一、先配置一个端点

可用配置放在 `wem.json` 的 `agent` 段。下面配置了两个端点：一个远程 Messages 服务，一个本地 Chat 服务。

```json
{
  "agent": {
    "default_model": "deepseek-v4-flash",
    "max_tokens": 8192,
    "temperature": 0.3,
    "providers": [
      {
        "id": "deepseek",
        "name": "DeepSeek",
        "wire": "anthropic_messages",
        "base_url": "https://api.deepseek.com/anthropic",
        "env_key": "DEEPSEEK_API_KEY",
        "reasoning_effort": "high",
        "models": [
          { "id": "deepseek-v4-flash", "ctx": 1000000 },
          { "id": "deepseek-v4-pro", "ctx": 1000000 }
        ]
      },
      {
        "id": "local-qwen",
        "name": "Local Qwen",
        "wire": "chat",
        "base_url": "http://127.0.0.1:11434/v1",
        "models": [
          { "id": "qwen3-coder", "ctx": 131072 }
        ]
      }
    ]
  }
}
```

`agent` 下的三个字段先决定全局取值：

| 字段 | 作用 | 缺省 |
|---|---|---|
| `default_model` | 会话没有指定模型时使用的模型名 | 空字符串 |
| `max_tokens` | 所有端点的最大输出 token 默认值 | `16384` |
| `temperature` | AgentRuntime 传给 Provider 的默认采样温度 | `0.3` |

每个 `providers[]` 条目描述一个端点。以下字段直接决定请求发往哪里：

| 字段 | 含义 |
|---|---|
| `id` | 端点标识，配置界面和日志用它区分端点 |
| `name` | 给人看的端点名称 |
| `base_url` | 模型 API 的根地址 |
| `wire` | 端点说哪种协议：`chat`、`responses` 或 `anthropic_messages` |
| `models` | 这个端点可路由的模型列表 |

`wire` 同时决定运行时使用哪个 Provider 实现：

| `wire` | Provider 实现 | 请求落点 |
|---|---|---|
| `chat` | `ChatClient` | `{base_url}/chat/completions` |
| `responses` | `ResponsesClient` | `{base_url}/responses` |
| `anthropic_messages` | `AnthropicClient` | `{base_url}/messages`，部分服务需要 `{base_url}/v1/messages` |

鉴权有两条配置路径。`api_key` 直接写明文 key；`env_key` 写环境变量名，运行时读取对应环境变量，结果进入 `ProviderConfig.api_key`。两者同时存在时，非空 `api_key` 优先。本地无鉴权端点可以不写这两个字段。

`models` 允许字符串和对象两种写法：

```json
{
  "models": [
    "legacy-model",
    { "id": "vision-model", "vision": true, "ctx": 200000 }
  ]
}
```

对象写法可以声明两项能力：`vision` 表示模型能否接收图片，缺省是 `false`；`ctx` 是该模型的上下文窗口，缺省使用 `DEFAULT_MAX_CONTEXT_TOKENS`，当前值是 `200000`。没有声明 `vision` 的模型遇到图片时会收到文字占位，不会被发送图片块。

模型名允许带 `[1M]` 之类的展示后缀。`normalize_model` 会在路由、能力查询和上游请求前去掉 `[...]`，所以展示名可以比 API 名多出上下文标注。

### 端点覆盖全局值

端点还可以设置一组覆盖参数。它们只影响当前端点，未填写时使用全局 agent 配置：

| 端点字段 | 用途 | 合流规则 |
|---|---|---|
| `max_tokens` | 该端点的最大输出 token | 端点值优先，否则用 `agent.max_tokens` |
| `temperature` | 该端点的采样温度 | 端点值优先，否则用运行时传入的 `agent.temperature` |
| `reasoning_effort` | 思考强度 | 端点值优先，否则用全局值 |
| `thinking_enabled` | 是否开启思考 | 端点值优先，否则用全局值 |
| `thinking_budget` | 思考 token 预算 | 端点值优先，否则用全局值 |
| `http_headers` | 静态 HTTP 请求头 | 与全局 `custom_headers` 按字段补齐 |
| `env_http_headers` | 从环境变量读取请求头 | 读取后覆盖同名的静态头 |
| `allow_empty_signature` | Anthropic 无签名思考块的兼容开关 | 端点自己的布尔值 |

请求头按组分层。端点自己的 `http_headers` 和 `env_http_headers` 先进入运行时；全局 `custom_headers` 只补齐端点没有的同名项。端点提供了 `Authorization` 时，Provider 实现不会自动添加 Bearer 头。

## 二、上层用 RPC 管理配置

TUI、网页桌面端和 VSCode 插件不直接读 `wem.json`。它们通过 daemon 的四个 RPC 使用模型配置：

| RPC | 参数 | 返回或用途 |
|---|---|---|
| `agent.config.read` | `{}` | 返回 `{"agent": ...}`，其中 `api_key` 已打码 |
| `agent.config.write` | `{"agent": ...}` | 合并写入模型配置，立即触发热重载 |
| `agent.model.list` | `{}` | 返回当前可路由的模型名 |
| `agent.provider.models` | `{"provider": {"id": "...", "wire": "...", "base_url": "...", "api_key": "..."}}` | 探测远端模型列表，也用于验证地址和凭据 |

`agent.config.write` 负责配置界面的三个基础字段：`providers`、`default_model`、`max_tokens`。它做合并写入，不会替换同一文件里的 `hooks`、`mcp_servers` 等其它配置。写入前先校验完整 JSON，再通过临时文件和 rename 原子落盘。

端点的思考参数、额外请求头、`vision`、`ctx` 等高级设置直接维护在 `wem.json`。无论是 RPC 写入还是手工编辑文件，daemon 最终都从同一份 `Config` 构建运行时对象。

手工保存文件后，`config_watcher` 等待 `300ms` 防抖窗口，然后读取并装配新配置。配置有效时替换共享 registry；解析或装配失败时保留旧配置，等待下一次保存。已经执行的请求继续使用捕获到的旧 `Provider`，下一步从新的 `ModelRegistry` 取路由。

### 从配置到可调用对象

`agent::endpoints::build_registry` 是产品配置进入 Provider 模块的装配入口：

```rust
let registry = wem_core::agent::endpoints::build_registry(&config.agent)?;
```

这个函数完成三件事：

1. 从每个端点配置解析 API key、HTTP 请求头和生成选项；
2. 与全局 agent 配置合流成 `ProviderConfig`；
3. 调用 `build_provider(wire, cfg)` 创建 Provider 实例，再交给 `ModelRegistry::from_providers`。

```mermaid
flowchart TB
    config["全局 agent 配置<br/>default_model / max_tokens / temperature"]
    info["端点配置<br/>连接 / 鉴权 / 模型 / 端点覆盖"]
    providerConfig["ProviderConfig<br/>已合流的构造参数"]
    provider["Provider<br/>ChatClient / ResponsesClient / AnthropicClient"]
    registry["ModelRegistry<br/>模型名 → Provider"]

    config --> providerConfig
    info --> providerConfig
    providerConfig --> provider
    info --> registry
    provider --> registry
```

`ProviderConfig` 是 Provider 模块的构造输入，包含：

```text
api_key
base_url
default_model
max_tokens
http_headers
generation
vision_models
allow_empty_signature
```

Provider 实例构造完成后，只保存不会随单次会话变化的端点配置。会话温度、模型名和思考设置仍由每次调用传入，因此同一个 `Provider` 实例可以同时服务多个会话。

## 三、按模型名找到对应端点

`ModelRegistry` 是一张“模型名到 Provider”的注册表。它不改写请求，也不执行重试；调用方先问它“这个模型交给谁”。

```rust
let (model, provider) = registry.resolve_route("deepseek-v4-flash")?;
```

返回值里的 `model` 是配置中实际注册的模型名，`provider` 是 `Arc<dyn Provider>`。路由规则只有三条：

1. 传入非空模型名时，按 `normalize_model` 后的名字查表；
2. 传入空字符串时，先用 `default_model`；
3. 默认模型没有注册时，回退到第一个成功注册的模型。

注册时按规范化模型名去重。同一个模型名出现在两个端点会直接返回装配错误，错误信息包含两个端点 id 和模型名。没有一个可路由模型时，`resolve_route` 返回“模型未注册”。

AgentRuntime 先用 `resolve_route` 取得模型对应的 Provider，再发起生成；它用 `registry.context_window(model)` 读取模型声明的上下文窗口。配置界面通过 `list_models` 展示可选模型；热重载摘要通过 `provider_count` 统计端点数。

切换备选模型同样由 AgentRuntime 决定。`ModelRegistry` 只负责把 `fallback_model` 再解析成对应 Provider。

## 四、调用一次流式生成

AgentRuntime 的主要入口是 `Provider::stream_generation`：

```rust
let (model, provider) = registry.resolve_route(&selected_model)?;
let mut events = provider
    .stream_generation(
        &context.system,
        &context.messages,
        &context.tool_defs,
        temperature,
        Some(&model),
        overrides,
    )
    .await?;

while let Some(item) = events.next().await {
    let event = item?;
    // 处理 TextDelta、ToolCallBegin、ToolCallDelta、ToolCallEnd 等事件
}
```

六个参数分别由上层提供：

| 参数 | 上层来源 |
|---|---|
| `system` | `ContextManager` 组装后的系统提示 |
| `messages` | `ContextManager` 当前窗口中的 `ContextMessage` |
| `tools` | 本步可用的 `ToolDef` 声明 |
| `temperature` | 会话的 agent 配置 |
| `model` | `resolve_route` 返回的实际模型名 |
| `overrides` | 会话级思考设置等 `GenerationOptions` 覆盖 |

第一次 `await` 返回外层 `Result`。连接、鉴权或请求序列化在建立阶段失败时，错误直接落在这里。流建立之后，解析失败或网络中断会作为 `GenerationEventStream` 中的错误项继续产生，因此消费循环仍要逐项处理 `Result`。

```rust
pub type GenerationEventStream =
    Pin<Box<dyn Stream<Item = Result<GenerationEvent, ProviderError>> + Send>>;
```

一组典型事件如下：

| 事件 | 上层动作 |
|---|---|
| `TextDelta` | 立即推给界面，同时累积最终正文 |
| `ThinkingDelta` | 显示思考过程，并累积到思考块 |
| `ThinkingSignature` | 与当前思考块一起保存，下一轮原样回传 |
| `ToolCallBegin` | 建立一次工具调用槽 |
| `ToolCallDelta` | 按调用 id 追加参数 JSON 片段 |
| `ToolCallEnd` | 参数已经完整，可以解析并执行工具 |
| `Done { usage }` | 记录输入、输出 token 用量，结束本次生成 |

```mermaid
sequenceDiagram
    participant R as AgentRuntime
    participant M as ModelRegistry
    participant P as Provider
    participant U as 上游模型 API

    R->>M: resolve_route(selected_model)
    M-->>R: model + Arc<dyn Provider>
    R->>P: stream_generation(system, messages, tools, ...)
    P->>P: 合并端点配置和本次会话设置
    P->>P: 转换成服务要求的请求格式
    P->>U: POST 并请求流式响应
    U-->>P: SSE / typed events
    P-->>R: GenerationEvent
    P-->>R: GenerationEvent
    P-->>R: Done { usage }
```

`complete_generation` 是另一条调用路径，用于只关心最终全文的请求。它接收 `system`、`messages`、`temperature`、`model` 和 `overrides`，没有 `tools`，返回 `Result<String, ProviderError>`。上下文压缩摘要走这条路径。

## 五、会话怎样覆盖端点设置

同一个生成参数可能来自三层，优先级从高到低：

1. 会话调用参数，例如模型、温度和 `GenerationOptions`；
2. 当前端点配置；
3. 全局 agent 配置的默认值。

会话思考档位由 `GenerationOptions::from_thinking` 转换：`"off"` 会显式关闭思考并清掉端点 `reasoning_effort`；`"low"`、`"medium"`、`"high"` 会开启思考并设置对应档位。未知值生成空覆盖，由上层校验。

调用 `Provider` 时，具体实现先用 `GenerationOptions::effective` 合并端点设置和本次会话覆盖，再按 `wire` 把内部消息转换成该服务要求的请求格式。AgentRuntime 和会话层始终只处理 `ContextMessage`、`ToolDef` 与 `GenerationEvent`。

```mermaid
flowchart LR
    global["全局 agent 配置<br/>默认值"] --> endpoint["端点配置<br/>局部覆盖"]
    endpoint --> providerConfig["ProviderConfig"]
    session["本次请求<br/>model / temperature / overrides"] --> provider["Provider"]
    providerConfig --> provider
    provider --> request["服务要求的请求格式"]
```

端点配置在构造时固定，生成参数在调用时传入。这样切换模型、修改思考档位或让多个会话共享同一个 Provider 时，不需要复制端点连接配置。

## 六、失败由 Provider 分类，重试由 Runtime 决定

Provider 把网络和协议错误归为 `ProviderError`：

| 错误 | 含义 | Runtime 的后续动作 |
|---|---|---|
| `Network` | 建连或读流时发生传输失败 | 可重试；已经输出正文时保留内容 |
| `Api { status, message }` | 非 2xx 响应 | `5xx` 可重试；`401`、`403` 通常需要修正凭据 |
| `RateLimited` | 429 限流 | 优先使用 `Retry-After`，否则指数退避 |
| `ContextTooLong` | 服务端明确报告上下文超窗 | 压缩上下文并重新组装后重发一次 |
| `Serialization` | 请求或响应无法序列化 | 结束本次生成 |
| `StreamParse` | 流式数据无法解析 | 结束本次生成 |

`ProviderError` 实现 `Retryable`：`Network`、`RateLimited` 和 `5xx` 属于可重试错误；超长、序列化和流解析错误不可按同一请求重试。`RetryPolicy::default` 定义为最多重试三次，首次退避一秒，单次退避上限三十秒，并带 ±20% 抖动。

```mermaid
flowchart TD
    error["ProviderError"] --> retryable{"同一请求可重试？"}
    retryable -->|"Network / 5xx / 429"| retry["RetryPolicy 退避重试"]
    retry --> request["重新调用 Provider"]
    retryable -->|"ContextTooLong"| compact["压缩上下文<br/>重新组装请求"]
    compact --> request
    retryable -->|"401 / 403 / 解析 / 序列化"| stop["结束本次生成"]
    request -->|"仍失败"| fallback["Runtime 可切 fallback_model 一次"]
    request -->|"成功"| events["继续消费 GenerationEvent"]
```

重试策略和模型回退都属于 AgentRuntime。流已经产生正文后再中断时，Runtime 保存已有正文，把本次运行收束成可恢复错误，不自动重放整段请求。

## 七、接一个新的模型端点

如果服务已经说其中一种 `wire`，上层只需要改配置：

1. 填写 `id`、`name`、`base_url` 和 `wire`；
2. 选择 `api_key`、`env_key` 或自定义请求头；
3. 在 `models` 中填写 API 模型名；
4. 为支持图片的模型加 `"vision": true`；
5. 填写准确的 `ctx`，否则上下文管理会按 `200000` 处理；
6. 设置端点默认模型和需要的思考参数；
7. 用 `agent.provider.models` 验证地址与凭据，再发起一次真实流式对话。

如果服务使用新的请求协议，需要同时增加三处：

1. 在 `WireApi` 中增加协议值；
2. 实现一个满足 `Provider` 的类型，把内部消息投影成新协议并解析成 `GenerationEvent`；
3. 在 `build_provider` 中按新 `WireApi` 创建 Provider 实例。

完成这三处后，配置、`ModelRegistry`、AgentRuntime 和客户端 RPC 继续使用原有接口。
