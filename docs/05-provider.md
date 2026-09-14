# Provider 模型接入层

> 状态：定稿。2026-08-22 首次成文，同日重写为完整版。
> 本文档是模型接入的实施蓝图；实现与文档冲突时，要么改实现要么改文档并注明原因。

## 这份文档管什么

provider/ 目录（约 4000 行）：三种协议的 LLM 客户端、配置到实例的装配、模型发现。它回答的问题是「上层只说『调一下 deepseek-v4-flash』，这背后发生什么」。上层（agent loop、压缩摘要）只见 Provider trait，不见任何协议细节。

## 核心立场：provider 是兼容性接口，不是标准实现

三个 client 看起来是同一种东西的三个副本，实际是对三家官方 API 的兼容层。每家的流式分块、usage 字段、思考链格式、鉴权头都有差异，这些差异全部吸收在这一层——向上只暴露统一的 StreamEvent（TextDelta / ToolCallBegin / ToolCallEnd / Thinking / Done）。校准基准是 deepseek 官方文档：遇到「标准该怎么实现」的分歧，以 deepseek 实测行为为准（这个立场来自早期 401/404 排错的经验，见 provider-compatibility 记录）。

三种实现（wire 协议）：

| client | 协议 | 端点 | 谁在用 |
|---|---|---|---|
| chat_client | OpenAI Chat Completions | POST {base_url}/chat/completions | glm、kimi、qwen、ollama 等大半家 |
| responses_client | OpenAI Responses | POST {base_url}/responses | deepseek 默认 |
| anthropic_client | Anthropic Messages | POST {base_url}/messages | Claude 官方 + 各家 anthropic 兼容端点 |

选哪个由配置决定（provider 的 wire 字段），代码不内置任何 provider 表——加一个新服务商是改 wem.json，不是改代码。

## 配置结构与装配

wem.json 的 [agent].providers 是一个列表，每项一个 ProviderInfo：

- id：标识（"deepseek"），配置引用和表单 key 还原按它匹配
- wire：三选一
- base_url：API 根地址。注意各家的路径习惯不同——OpenAI 兼容通常写到 /v1，deepseek 不带，anthropic 兼容端点有的带有的不带（发现层的双候选就是为这个，见下）
- api_key / env_key：key 的两种给法。api_key 是明文（个人本地方便，优先）；env_key 是环境变量名（key 不落盘）；都不给适用于本地无鉴权端点（ollama、vLLM）。读取顺序在 ProviderInfo::api_key()
- models：模型条目列表（能力声明，见下节）
- RequestOptions 局域字段（思考强度、温度、预算）：和 [agent] 全局默认合并，局域优先（两级合流点在 factory.rs）

装配链：factory.rs 的 build_from_config 读配置 → 每个 provider 构造 ClientConfig → 各 client::new()。热重载走同一条链（daemon.md 的 config_watcher）。

## 模型条目：能力声明

models 列表的每个条目两种写法（serde untagged）：纯字符串（"deepseek-v4-flash"，无声明）或对象（{"id": "...", "vision": true, "ctx": 128000}）。

- vision：true 的模型收到图片正常投影（Chat 协议的 image_url、Responses 的 input_image、Anthropic 的 base64 source）；false 的降级成文字占位——给不支持图片的模型发图会 400，宁可降级。声明进 vision_models 集合（构造 client 时传入），投影层按 normalize 后的模型名匹配
- ctx：上下文窗口 token 数。压缩阈值（窗口 × 0.85）、tool result 截断上限都按它算。模型窗口差异巨大（128k 到 1M），手写 200k 默认对 deepseek 偏乐观——压缩会来得比预期晚。窗口是模型属性不是房间属性，每轮组装前解析（loop_runner 调 set_window_for_model），切模型窗口跟着走

模型名的展示标注后缀（deepseek-v4[1M]）由 normalize_model 剥离——API 只认纯名，deepseek 的 Responses 端点带标注直接 400。

## 模型发现（discovery.rs）

场景：你在 /config 里新加一个 provider，填了地址和 key，怎么知道有哪些模型可用？手打模型名容易拼错，key 对不对也要发一条消息才知道。

「从服务商拉取」按钮背后是 fetch_model_list：GET {base_url}/models，返回 {"data":[{"id":...}]}（OpenAI 兼容和 Anthropic 的列表端点形状一致）。拉取成功 = 地址和 key 都配对了——兼作连接测试，省掉「发条消息试试」的盲测。失败返回人话错误（401 附「检查 API key」，连接失败附「检查地址和网络」）。

两个实现细节：

- key 的打码值（***尾4）在 daemon 内还原成真值再探测——表单里的打码值只是显示形态，真 key 不出 daemon
- Anthropic 兼容端点的 base_url 有两种写法（带 /v1 的官方形态、不带的兼容形态），列表端点备两个候选逐个试。智谱的 anthropic 端点实测：不带 /v1 的请求返回 HTTP 200 但 data 为空（壳 404），按空壳兜底到带 /v1 的候选

## 模型注册表（model_registry.rs）

build_from_config 的产物交给 ModelRegistry：HashMap「模型名 → (Provider 实例, ProviderInfo)」。职责：

- 路由：resolve(模型名) → 端点。空名回退默认模型
- 默认模型：配置的 default_model；它不存在某 provider 的 models 里时回退第一个已注册模型（配置不一致时不 panic）
- 窗口查询：context_window(模型名) → 模型条目声明的 ctx

每轮 loop 从注册表重新解析（热重载换配置下一轮生效）。注册表本身在 hub 的 RwLock 里，reload 原地换新。

## 流式解析的协议差异（各 client 内部）

三家解析器的差异举例（完整逻辑在各 client 文件，这里给个量级感）：

- Chat：SSE 的 choices[].delta 流式分块；finish_reason == "tool_calls" 收口工具调用；思考链在 reasoning_content 字段（glm/deepseek 扩展）；usage 在末尾的 include_usage chunk
- Responses：事件序列（response.output_text.delta 等）；工具调用是独立的 item 流；reasoning 是一种 item 类型
- Anthropic：content_block_start/delta/stop 事件序列；工具调用的 index → id 映射要跨事件维护（单条消息多个工具调用时）；思考链是 thinking 块

工具调用的 args 都是跨多个 delta 拼接的 JSON 字符串——截断防御（agent-loop.md）在 loop 层统一处理，解析层只负责拼。

## 已知怪癖与欠账

各家 OpenAI 兼容端点的差异（不回 usage、鉴权头接管、流式细节）目前散在各 client 的 if 分支。规划：收拢成 per-provider 的 compat 结构（Pi 的做法：Model.compat 显式声明，按 baseUrl 自动取用），等下次被新怪癖坑的时候顺势做——现在专门做一遍是过度设计。

当前已吸收的怪癖记录在代码注释里（chat_client 的 has_custom_auth：用户自定义 Authorization 头时不再自动加 Bearer，Azure 场景；Windows 的 PowerShell 默认 shell 和 UTF-8 编码强制，在 shell_ops 但同属兼容性工作）。
