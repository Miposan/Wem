# 三项补齐：思考字段探测、用量缓存分账、缓存路由 key

这一篇是一次查缺的结果：拿 Pi 的 provider 层对照我们的三个 wire 实现，找出「协议里已经存在、我们没收进来」的能力。筛掉所有「等真实需求再说」的（provider 广度、OAuth、compat 开关体系），剩下三件——每件都是小改动、真实收益、互相独立可分批做。先写设计，审完再动代码。

## 一、思考字段探测（Chat）

**现状。** ChatClient 收思考只认一个字段名：`CHAT_THINKING_FIELD` 固定为 `reasoning_content`，流式 delta 解析和回传（thinking_kv）都只走这一个 key。

**为什么是问题。** 思考的字段名在生态里没有统一：deepseek/glm/kimi/qwen 用 `reasoning_content`，Nvidia NIM 用 `reasoning`，还有端点用 `reasoning_text`。接这类端点时思考**静默丢失**——不报错，界面上就是没有思考块，比 400 更难发现。

**方案。**

- 收侧：delta 解析改为逐 key 探测，顺序 `reasoning_content` → `reasoning` → `reasoning_text`，取第一个非空的。每条 delta 只会带其中一个 key，探测无需跨 chunk 状态（Pi 同款顺序，它的注释还提醒了个坑：个别端点两个字段同内容，只取第一个防重复）。
- 回传侧：`ProviderInfo` 加可选字段 `thinking_field`（默认不配 = `reasoning_content`），实测端点用别的名字时在 wem.json 里配一个。与 `allow_empty_signature` 同风格——兼容标志进端点配置。

**设计决策：回传为什么不跟着收侧自动走。** 收侧探测是免费的，但回传时客户端并不知道上一轮思考是从哪个字段收来的——消息模型（ContentBlock::Thinking）不存 wire 字段名，也不应该存：字段名是端点的属性，不是消息的属性，进配置面比进消息模型干净。

**验收。** 三种字段名的 delta 各解析出 ThinkingDelta；一条 delta 带两个字段时只取第一个；`thinking_field` 配置覆盖回传 key；不配时行为与现在完全一致。

## 二、用量缓存分账（三协议）

**现状。** TokenUsage 只有 `input_tokens` / `output_tokens` 两项，三家解析都只填这两个。Anthropic 侧我们每个请求都打 `cache_control` 断点，但**命中了多少完全看不见**；deepseek 的 `prompt_cache_hit_tokens`、OpenAI 的 `prompt_tokens_details.cached_tokens` 也全部丢弃。

**为什么是问题。** 缓存命中率是断点打法有效性的唯一证据——打三个断点到底省了多少钱，现在无从验证。将来做成本统计，缓存命中按十分之一计价，不分开记账就算不了账。

**方案。**

- TokenUsage 加两字段：`cache_read_tokens`（命中）、`cache_creation_tokens`（写入），u32，默认 0。
- 内部语义定为**四路分账**：`cache_read`（缓存命中）、`cache_creation`（缓存写入）、`input`（未命中的新鲜输入）、`output`。总输入 = 三者相加。
- wire 语义差异在具体实现中抹平，各家的原始含义不同：

| 协议 | wire 语义 | 投影 |
|---|---|---|
| Anthropic | `input_tokens` 本就不含缓存，天然四路（`cache_read_input_tokens` / `cache_creation_input_tokens`） | 原样直填 |
| OpenAI 系（Chat 与 Responses） | `prompt_tokens` / `input_tokens` **已含**缓存命中，`cached_tokens` 是子集 | `cache_read = cached_tokens`，`input = 总数 − cached_tokens` |
| deepseek Chat | `prompt_cache_hit_tokens` + `prompt_cache_miss_tokens` = `prompt_tokens` | `cache_read = hit`，`input = miss` |

  `cache_creation` 只有 Anthropic 有；它的 `ephemeral_5m` / `ephemeral_1h` 两档细分本期不单独暴露，加总即可。

- 流向：loop_runner 发的 Usage 事件（wem-protocol 的 event.rs）照 `compact` / `by_source` 的既有先例加两字段（`serde(default)`），旧事件流反序列化不受影响。TUI 状态栏本期最小消费：累计数加上，footer 显示「缓存命中」一行，不做更多。
- **calibrate 口径要跟着改**：上下文计量锚点应该对准「模型看到的全量输入」，即 `input + cache_read + cache_creation`。现在的 calibrate 只吃 input_tokens——Anthropic 端 input 不含缓存，锚点会系统性偏小，context% 低估。这是正确性问题，不是可选项。

**验收。** 三家 usage 样例的解析测试（含 OpenAI 子集减法、deepseek 两字段）；旧事件（无新字段）反序列化兼容测试；calibrate 锚点按总输入的测试。

## 三、缓存路由 key（Chat 与 Responses）

**现状。** Chat 和 Responses 实现都不发 `prompt_cache_key`。

**为什么是问题。** OpenAI 官方按这个 key 做缓存路由粘性：同 key 的请求尽量落到同一台缓存机器，前缀命中率比纯自动匹配稳。Pi 每次请求都带（拿 sessionId 当 key），这是它对 Chat/Responses 侧缓存利用的标配。不发等于白丢一份官方红利。

**方案。**

- `ProviderConfig` 加 `cache_key: Option<String>`；Turn 开始时由 AgentRuntime 填入**会话 id**，随该 Turn 的 Provider 快照固定。
- Chat 与 Responses 的请求投影为 `prompt_cache_key`；Anthropic 不发——显式断点是它自己的缓存语言，两套不混。
- `prompt_cache_retention` 不发（默认缓存时长够用；Pi 也只对 api.openai.com 发）。
- deepseek 参数表没有这个字段，静默忽略，无害。

**设计决策：为什么 cache key 放在 Turn 级 ProviderConfig。** key 的正确粒度是**会话**：同会话的前缀才可能命中，所以 key 必须一会话一个。全局端点模板不能写死 key；构造 Turn 快照时写入会话 id，才能既保持 Provider 配置单一，又避免不同会话挤兑同一台缓存节点。

**验收。** 带 cache_key 时请求体含 `prompt_cache_key`；不配时字段不出现；Anthropic 请求体不出现该字段。

## 改动清单

| 文件 | 改什么 |
|---|---|
| wem-core/src/agent/provider/types.rs | ProviderConfig 加 `cache_key` |
| wem-protocol/src/provider.rs | ProviderInfo 加 `thinking_field`（serde default） |
| wem-protocol/src/event.rs | Usage 事件加 `cache_read_tokens` / `cache_creation_tokens`（serde default） |
| wem-core provider/types.rs | TokenUsage 加两字段 |
| wem-core provider/chat_client.rs | delta 三 key 探测；回传 thinking_field；usage 解析 cached 双形态；发 prompt_cache_key |
| wem-core provider/responses_client.rs | usage 解析 cached_tokens；发 prompt_cache_key |
| wem-core provider/anthropic_client.rs | usage 解析 cache_read / cache_creation |
| wem-core agent/runtime/loop_runner.rs | 请求带会话 id 当 cache_key；calibrate 按总输入 |
| wem-tui | token 累计与 footer 加缓存命中显示 |
| docs/11-daemon/03-config.md | providers 可选字段表补 `thinking_field` 一行 |

## 明确不做的

- **compat 开关体系**：不建。三十个开关是 Pi 对三十家实测的沉淀；我们端点还少，运行时降级（404 壳换端点、cache_control 400 去断点重发）加按需配置标志的路线更省，等端点清单厚了再结构化。
- **provider 广度与 OAuth**：Google、Bedrock、Azure、Claude 订阅 token——等真实需求立项。
- **reasoning_details 结构化回放**：OpenRouter 专用形态，等接 OpenRouter 再说。
- **prompt_cache_retention**：默认时长够用。
