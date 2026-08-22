# Provider 模型接入层

> 状态：定稿。2026-08-22 首次成文。
> 本文档是模型接入的实施蓝图；实现与本文冲突时，要么改实现要么改文档并注明原因。

## 定位

provider 层把「调一次 LLM」统一成一个 trait（Provider），上层（agent loop、压缩摘要）不感知底层协议。三种实现对应三种 wire 协议：

- chat_client：OpenAI Chat Completions（/chat/completions）——glm、kimi、qwen、ollama 等
- responses_client：OpenAI Responses（/responses）——deepseek 默认走它
- anthropic_client：Anthropic Messages（/v1/messages）——Claude 官方和各家的 anthropic 兼容端点（deepseek、智谱都提供）

配置全在用户的 wem.json（[agent].providers），代码不内置任何 provider 表。每个 provider 声明 wire、base_url、key，models 列表声明该端点可用模型。

## Provider 是兼容性接口

三种协议不是「标准实现」的三个副本，是对三家官方 API 的兼容层。校准基准是 deepseek 官方文档（遇到语义分歧以它为准）。Windows 上 PowerShell 是默认 shell、各家对 usage 字段、流式分块、思考链字段的处理差异，都吸收在这一层，不向上泄漏。

Key 的给法两种：provider 的 api_key 字段（明文，优先）或 env_key 环境变量名（key 不落盘）。都不给适用于本地无鉴权端点（ollama）。

## 模型是属性载体

models 列表的每个条目可以声明能力：

- vision：true 的模型收到图片正常投影；false 的降级成文字占位（防 400）
- ctx：上下文窗口 token 数。压缩阈值和结果截断按它算。缺省用全局默认（200k）

模型名里的上下文标注后缀（deepseek-v4[1M] 这种展示约定）由 normalize_model 剥离——API 只认纯名。

上下文窗口是模型属性，房间不持有：每轮组装前按「模型声明 > 全局默认」解析（ContextManager::set_window_for_model），切模型后窗口跟着走。

## 模型发现

discovery.rs 的 fetch_model_list 调 provider 的模型列表接口（GET {base_url}/models），配置界面的「从服务商拉取」背后是它。拉取成功 = 地址和 key 都配对了（兼作连接测试），失败把人话错误带回表单。key 的打码值在 daemon 内还原成真值，原文不出服务边界。

Anthropic 兼容端点有两种 base_url 写法（带 /v1 和不带），模型列表端点也备两个候选逐个试——智谱的 anthropic 端点不带 /v1 的列表请求返回 200 空壳（HTTP 200 但 data 为空），按空壳兜底到带 /v1 的那个。

## 模型注册表

ModelRegistry 从配置构建「模型名 → (provider 端点, 模型信息)」路由表。会话按选定的模型名路由到端点（空名回退默认模型）。每轮从注册表重新解析（热重载换配置下一轮生效）。

## 请求选项的两级合流

RequestOptions（思考强度、思考开关、预算、温度）由 provider 局域配置和 [agent] 全局默认合并（局域优先），构造 client 时一次定型。每个协议自己决定投影方式——无对应字段的忽略。

## 已知怪癖清单（compat 的欠账）

各家 OpenAI 兼容端点的差异（不回 usage、流式分块差异、鉴权头接管）目前散在各 client 的 if 分支里。规划：收拢成 per-provider 的 compat 结构体（Pi 的做法），等下次被新怪癖坑的时候顺势做。
