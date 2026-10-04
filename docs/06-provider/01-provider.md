# 06 · provider：怎么接上各种模型服务商

> 这篇讲内核里「跟模型说话」的那一层。它上面的使用者是 agent 循环（04-agent-runtime）。

## 这层解决什么问题

上层（agent 循环、压缩摘要这些）只想知道一件事：**「调一下某个模型，把它的回答流式拿回来」**。它不想知道这个模型是走 OpenAI 的协议、还是 Anthropic 的协议，也不想知道每家的流式数据长什么样。

provider 这一层就负责把这些差异全部挡在下面。上层看到的只有一个统一接口（`Provider` trait），和一组统一的事件流（`StreamEvent`）。你让上层换模型、换服务商，它一行都不用改。

这层干三件事：

1. **三种协议的客户端**：分别对接 OpenAI Chat、OpenAI Responses、Anthropic Messages 三套官方接口。
2. **配置到实例的装配**：读 `wem.json`，把每个服务商配置变成一个可用的客户端实例。
3. **模型发现**：帮你从服务商那里拉回来「它有哪些模型可用」。

## 一个核心立场：这层是「兼容层」，不是「标准实现」

三种客户端看起来像是「同一种东西的三个副本」，其实不是。它们是对三家官方 API 的**兼容层**。每家都有自己的一套小脾气：

- 流式数据怎么分块，各家不一样；
- token 用量（usage）放在哪、放不放，各家不一样；
- 思考链（reasoning）用什么格式，各家不一样；
- 鉴权头怎么带，各家也不一样。

这些差异**全部在这层被吸收掉**，往上一层只暴露统一的事件流（`StreamEvent`）：

```rust
// 上层看到的只有这几种事件，不区分是哪个服务商来的
enum StreamEvent {
    TextDelta      // 一段回复文字
    ThinkingDelta  // 一段思考文字
    ToolCallBegin  // 开始一次工具调用
    ToolCallDelta  // 工具调用参数的一段
    ToolCallEnd    // 工具调用参数拼完了
    Done           // 这条回复结束
}
```

一个重要的校准基准：**遇到「标准该怎么实现」有分歧时，以 DeepSeek 的实测行为为准。** 因为 DeepSeek 是我们最主要的使用对象，它的行为就是实际要对齐的目标。

## 三种客户端，选哪个由配置决定

| 客户端 | 对接的协议 | 请求打到哪 | 谁在用 |
|---|---|---|---|
| `chat_client` | OpenAI Chat Completions | `POST {base_url}/chat/completions` | glm、kimi、qwen、ollama 等一大半 |
| `responses_client` | OpenAI Responses | `POST {base_url}/responses` | DeepSeek 默认 |
| `anthropic_client` | Anthropic Messages | `POST {base_url}/messages` | Claude 官方，以及各家兼容 Anthropic 的端点 |

选哪一个，由配置里的 `wire` 字段说了算。**代码里不内置任何服务商表**——加一个新服务商是改 `wem.json`，不是改代码。

## 配置怎么变成可用的客户端

`wem.json` 里的 `[agent].providers` 是一个列表，每一项对应一个服务商（`ProviderInfo`）：

- **`id`**：标识（比如 `"deepseek"`）。配置引用、表单回填都按它匹配。
- **`wire`**：三种协议里的一种（见上表）。
- **`base_url`**：API 的根地址。注意各家的路径习惯不一样——OpenAI 兼容的通常要写到 `/v1`，DeepSeek 不带，Anthropic 的兼容端点有的带有的不带（「模型发现」那一节的双候选就是为这个准备的）。
- **`api_key` / `env_key`**：给 key 的两种方式。`api_key` 是直接写明文（个人本地用，最方便，优先用它）；`env_key` 是写一个环境变量的名字（key 不落在配置文件里）；两个都不给，就适用于本地那些不要鉴权的端点（比如 ollama、vLLM）。到底用哪个，读取顺序在 `ProviderInfo::api_key()` 里。
- **`models`**：模型条目列表（见下一节）。
- **请求选项的覆盖**（思考强度、温度、预算这些）：会跟 `[agent]` 里的全局默认**合并**，这一项的设了就以它为准（两级合流的地方在 `factory.rs`）。

**装配链**只有一条：`factory.rs` 的 `build_from_config` 读配置 → 给每个服务商构造一份 `ClientConfig` → 各自 `client::new()`。热重载（08-daemon 里讲的）走的也是这条链，换配置下一轮对话就生效。

## 模型条目：给每个模型声明它的能力

`models` 列表里的每一项有两种写法（用 serde 的 untagged，也就是两种形状自动识别）：

- 纯字符串，比如 `"deepseek-v4-flash"`——不声明任何能力；
- 或者一个对象，比如 `{"id": "...", "vision": true, "ctx": 128000}`。

两个能力字段的含义：

- **`vision`**：这个模型能不能看图。`true` 的话，发过去的图片会正常投影成图片（Chat 协议用 `image_url`、Responses 用 `input_image`、Anthropic 用 base64）；`false` 的话，图片会**降级成一段文字占位**——因为给不支持图片的模型发图会直接报 400，宁可降级也不要报错。这个声明会进一个 `vision_models` 集合（构造客户端时传进去），投影时按归一化后的模型名匹配。
- **`ctx`**：这个模型能吃多长的上下文（多少 token）。**压缩的阈值**（窗口 × 0.85）和 **tool result 的截断上限**都按它算。这一点很要紧，因为模型之间的窗口差异巨大（从 128k 到 1M），如果手写一个 200k 的默认值，对 DeepSeek 来说是偏乐观的——结果就是压缩来得比预期晚。窗口是**模型**的属性、不是**会话**的属性，所以每一轮组装上下文之前都要重新解析（循环里的 `set_window_for_model`），切换模型时窗口跟着变。

图片的读取与编码也在这一层。消息块里只存文件路径，投影时才读文件、编码成 base64；编码结果按（路径, mtime）缓存——历史里的图片每一轮请求都会重发，不缓存就是每轮重复一次磁盘读加一次 MB 级编码。超过载荷上限的图（Anthropic 拒收 base64 后 5MB 以上的请求）先缩放重编码成 PNG，在投影层解决掉，不让模型收到一句「自己想办法压缩」。

还有个细节：模型名在展示时可能带一个标注后缀（比如 `deepseek-v4[1M]`），这个后缀由 `normalize_model` 剥掉——因为 API 只认纯名字，DeepSeek 的 Responses 端点带上标注会直接报 400。

## 模型发现：帮你查有哪些模型可用

场景是这样的：你在 `/config` 里新加了一个服务商，地址和 key 都填了，可怎么知道它有哪些模型？靠手打名字容易拼错，key 填得对不对也得发一条消息才知道。

`/config` 里那个「从服务商拉取」按钮，背后调的是 `fetch_model_list`：`GET {base_url}/models`，返回的形状是 `{"data":[{"id":...}]}`（OpenAI 兼容的端点和 Anthropic 的列表端点形状一样）。

有个好用的副作用：**拉取成功，就说明地址和 key 都配对了**——等于顺手做了一次连接测试，省掉「发条消息试试」这种盲试。失败时返回的是人话错误（401 附「检查 API key」，连接失败附「检查地址和网络」）。

两个实现细节：

- 表单里显示的 key 是打码过的（`***` 加尾四位）。真正探测前，daemon 内部会把这个打码值还原成真 key 再发——打码只是显示的样子，真 key 不出 daemon。
- Anthropic 兼容端点的 `base_url` 有两种写法（官方那种带 `/v1`、兼容那种不带），所以列表端点备了两个候选逐个试。智谱的 Anthropic 端点实测下来：不带 `/v1` 的请求会返回 HTTP 200 但 `data` 是空的（是个空壳 404），所以遇到空壳就退回带 `/v1` 的候选。

## 模型注册表：一张「模型名 → 客户端」的表

装配的产物交给 `ModelRegistry`，它就是一张哈希表：「模型名 → （客户端实例, 服务商配置）」。它的职责：

- **路由**：`resolve(模型名)` 找到对应的客户端。名字是空的就回退到默认模型。
- **默认模型**：用配置里的 `default_model`；如果这个名字不在任何服务商的 `models` 里，就回退到第一个已注册的模型（配置写得不一致时不 panic）。
- **窗口查询**：`context_window(模型名)` 返回这个模型声明的 `ctx`。

每一轮对话都从注册表重新解析一次（这样热重载换配置下一轮就生效）。注册表本身放在一个读写锁里，重载时原地换成新的。

## 三家协议的流式数据长什么样

这三家的解析差异，各举一点（完整的逻辑在各客户端的文件里，这里给个大致感觉）：

- **Chat**：SSE 流，分块在 `choices[].delta` 里；`finish_reason == "tool_calls"` 表示工具调用收尾；思考链在 `reasoning_content` 字段（glm / deepseek 的扩展）；用量在末尾那个 `include_usage` 分块里。
- **Responses**：一串事件序列（`response.output_text.delta` 这类）；工具调用是独立的 item 流；思考链是一种 item 类型。
- **Anthropic**：`content_block_start` / `delta` / `stop` 事件序列；工具调用需要一个「按 index 找 id」的映射，而且要跨事件维护（一条消息里可能有多个工具调用）；思考链是 thinking 块。

一个共同点：工具调用的参数（`args`）是一个跨好几个 delta 拼起来的 JSON 字符串，拼接在这一层做。**截断的防御**（也就是参数没拼完整的情况）统一放在循环那一层处理，这里只管拼。

## 已知的小毛病和以后要还的账

各家「OpenAI 兼容」端点之间的那些差异（不回 usage、接管鉴权头、流式的细节），目前是散在各个客户端的 `if` 分支里。规划是以后收拢成一个「按服务商区分的兼容结构」（Pi 的做法：在模型上显式声明 `compat`，按 `baseUrl` 自动取用）。但这个先不急——等下次真被某个新怪癖坑到了，顺手做正好；现在专门做一遍是过度设计。

已经吸收掉的怪癖记在代码注释里，比如：`chat_client` 的 `has_custom_auth`（用户自己设了 `Authorization` 头时，就不再自动加 `Bearer`，Azure 场景要用）；Windows 上 PowerShell 的默认 shell 和强制 UTF-8 编码（这部分在 `shell_ops`，但同属「兼容性」这一类活）。

---

**上一篇** [05-agent-tools](../05-agent-tools/README.md)（工具系统）；模型接入讲完了。**下一篇** [07-knowledge/01-knowledge.md](../07-knowledge/01-knowledge.md)——知识库怎么存。
