# 三项补齐：思考字段探测、用量缓存分账、缓存路由 key

同一个 wire 协议，我们只收了其中一部分字段。拿 Pi 的 provider 层逐一对照，可以找出三处「协议里已经存在、我们没收进来」的能力。筛掉所有「等真实需求再说」的（provider 广度、OAuth、compat 开关体系）之后，剩下三件，每件都是小改动、真实收益、互相独立，可以分批做。下面按思考字段探测、用量缓存分账、缓存路由 key 的顺序写设计，审完再动代码。

## 一、思考字段探测（Chat）

**现状。** ChatClient 接收思考只认一个字段名：`CHAT_THINKING_FIELD` 固定为 `reasoning_content`，流式 delta 解析和回传（`thinking_key`）都只走这一个 key。

**为什么是问题。** 思考的字段名在生态里没有统一：deepseek/glm/kimi/qwen 用 `reasoning_content`，Nvidia NIM 用 `reasoning`，还有端点用 `reasoning_text`。接这类端点时思考**静默丢失**：不报错，界面上就是没有思考块，比 400 更难发现。

**方案。**

- 收侧：delta 解析改为逐 key 探测，顺序 `reasoning_content` → `reasoning` → `reasoning_text`，取第一个非空的。每条 delta 只会带其中一个 key，探测无需跨 chunk 状态（Pi 用同样的顺序；它的注释还提示了一个例外：个别端点两个字段内容相同，只取第一个，免得重复）。
- 回传侧：`ProviderInfo` 加可选字段 `thinking_field`（默认不配 = `reasoning_content`），实测端点用别的名字时在 wem.json 里配一个。这与 `allow_empty_signature` 同风格：兼容标志进端点配置。

**设计决策：回传为什么不跟着收侧自动走。** 收侧探测是免费的，但回传时客户端并不知道上一轮思考是从哪个字段收来的。消息模型（`ContentBlock::Thinking`）不存 wire 字段名，也不应该存：字段名是端点的属性，不是消息的属性，进配置面比进消息模型干净。

**验收。** 三种字段名的 delta 各解析出 ThinkingDelta；一条 delta 带两个字段时只取第一个；`thinking_field` 配置覆盖回传 key；不配时行为与现在完全一致。

## 二、用量缓存归一（三协议）

**现状（已实现）。** provider 的 `Usage`（单次上报的内部形状）三字段齐全并已归一：`input_tokens` = **完整 prompt token 数（含缓存命中与写入）**，`cached_input_tokens` = 其中命中缓存的子集，`cache_creation_input_tokens` = 写入缓存的部分。三家解析都在这里对齐，消费方不按 provider 区分。

**为什么是问题。** 缓存命中率是断点打法有效性的唯一证据：打三个断点到底省了多少钱，现在无从验证。将来做成本统计，缓存命中按十分之一计价，不分开记账就算不了账。

**方案。**

- `Usage` 增加 `cached_input_tokens`（命中）与 `cache_creation_input_tokens`（写入）两个 u32 字段，默认 0。
- **口径定为「完整 prompt + 命中子集」**（原先设想的是四路分账：input=新鲜输入，总输入=三者相加）。这样 `input_tokens` 自带全量语义，calibrate 锚点、命中率分母、token 累计都直接用它；四路分账会让每个消费方各自求和，同一事实三处推导。
- 各家 wire 的原始含义不同，差异在具体实现里抹平：

| 协议 | wire 语义 | 投影 |
|---|---|---|
| Anthropic | `input_tokens` 本就不含缓存，缓存读取/写入独立计数 | 解析时相加：`input = input + cache_read + cache_creation` |
| OpenAI 系（Chat 与 Responses） | `prompt_tokens` / `input_tokens` **已含**缓存命中，`cached_tokens` 是子集 | 直填总数；`cached = cached_tokens` |
| deepseek Chat | `prompt_cache_hit_tokens` + `prompt_cache_miss_tokens` = `prompt_tokens` | 直填 `prompt_tokens`；`cached = prompt_cache_hit_tokens` |

  `cache_creation` 只有 Anthropic 有；它的 `ephemeral_5m` / `ephemeral_1h` 两档细分本期不单独暴露，加总即可。

- 流向：loop_runner 发的 Usage 事件（`wem-protocol/src/wire/agent/event.rs`）把服务商的回报放在 `report` 里，带 `cached_input_tokens` / `cache_creation_input_tokens`（`serde(default)`）。投影就在 loop_runner：provider 的 `Usage` 是内部对象，出线前换算成接口对象的 `UsageReport`。请求发出前的那条只有占用估算，没有 `report`：「没有回报」不写成 0，否则界面分不清「命中为零」和「还没回报」。消费方见文末落点表。
- **calibrate 锚点**：归一口径下 input_tokens 天然是「模型看到的全量输入」，calibrate 无需再求和；四路分账版本要求的「锚点 = 三者相加」随归一一起消解。

**验收（已过）。** 三家 usage 样例的解析测试（Anthropic 相加归一、OpenAI 子集、deepseek 命中字段）；`cache_hit_percent` 的累计/钳位/reset 测试；状态栏芯片的渲染测试。

## 三、缓存路由 key（Chat 与 Responses）

**现状。** Chat 和 Responses 实现都不发 `prompt_cache_key`。

**为什么是问题。** OpenAI 官方按这个 key 做缓存路由粘性：同 key 的请求尽量落到同一台缓存机器，前缀命中率比纯自动匹配稳。Pi 每次请求都带（拿 sessionId 当 key），这是它对 Chat/Responses 侧缓存利用的标配。不发就等于放弃这份官方提供的稳定命中率。

**方案。**

- `ProviderConfig` 加 `cache_key: Option<String>`；Turn 开始时由 AgentRuntime 填入**会话 id**，随该 Turn 的 Provider 快照固定。
- Chat 与 Responses 的请求投影为 `prompt_cache_key`；Anthropic 不发：显式断点是它自己的缓存机制，两套不混。
- `prompt_cache_retention` 不发（默认缓存时长够用；Pi 也只对 api.openai.com 发）。
- deepseek 的参数表没有 `prompt_cache_key`，收到也会静默忽略，无害。

**设计决策：为什么 cache key 放在 Turn 级 ProviderConfig。** key 的正确粒度是**会话**：同一个会话的前缀才可能命中，所以每个会话要有自己的 key。全局端点模板不能写死 key；构造 Turn 快照时写入会话 id，才能既保持 Provider 配置单一，又避免不同会话抢占同一台缓存节点。

**验收。** 带 cache_key 时请求体含 `prompt_cache_key`；不配时字段不出现；Anthropic 请求体不出现该字段。

## 改动清单

| 文件 | 改什么 |
|---|---|
| wem-agent-core/src/provider/config.rs | ProviderConfig 加 `cache_key` |
| wem-protocol/src/settings/provider.rs | ProviderInfo 加 `thinking_field`（serde default） |
| wem-protocol/src/wire/agent/event.rs | Usage 事件加 `cached_input_tokens` / `cache_creation_input_tokens`（serde default） |
| wem-agent-core/src/vocabulary/usage.rs | `Usage` 加两字段 |
| wem-agent-core/src/provider/api/chat.rs | delta 三 key 探测；回传 thinking_field；usage 解析 cached 双形态；发 prompt_cache_key |
| wem-agent-core/src/provider/api/responses.rs | usage 解析 cached_tokens；发 prompt_cache_key |
| wem-agent-core/src/provider/api/anthropic.rs | usage 解析 cache_read / cache_creation |
| wem-agent agent/runtime/loop_runner.rs | 请求带会话 id 当 cache_key；calibrate 按总输入 |
| wem-tui | token 累计（env 缓存命中字段）+ 状态栏 `cache N%` 芯片 + `/status` 命中明细 |
| daemon 配置文档 | providers 可选字段表补 `thinking_field` 一行 |

## 明确不做的

- **compat 开关体系**：不建。三十个开关是 Pi 对三十家实测的沉淀；我们端点还少，运行时降级（404 壳换端点、cache_control 400 去断点重发）加按需配置标志的路线更省，等端点多了再结构化。
- **provider 广度与 OAuth**：Google、Bedrock、Azure、Claude 订阅 token——等真实需求立项。
- **reasoning_details 结构化回放**：OpenRouter 专用形态，等接 OpenRouter 再说。
- **prompt_cache_retention**：默认时长够用。
