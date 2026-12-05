//! 配置文件的形状 → 内核要的配置。
//!
//! 文件的形状（[agent] 段、audio 段、providers 与 mcp_servers 条目）是前端表单与
//! daemon 之间的约定，住在 wem-protocol 的 settings；内核只认自己那一套词
//! （wem-agent 的 AgentSettings / AudioConfig / McpServerConfig、model 的
//! ProviderInfo）。这里是唯一的翻译处：解构穷尽（不带 ..），文件里多一个内核
//! 可能要用到的字段时，这里先编译不过，逼着决定要不要跟着读。

use wem_agent::agent::context::{ContextLimits, ContextPolicy};
use wem_agent::agent::hook::{HookConfig, HookEvent};
use wem_agent::agent::settings::AgentSettings;
use wem_agent::agent::tools::McpServerConfig;
use wem_agent::audio::{AudioBackend, AudioConfig, AudioProvider};
use wem_agent_core::model::{ModelInfo, ProviderInfo, WireApi};
use wem_protocol::settings;

// ─── agent 段 ─────────────────────────────────────────────────

/// [agent] 段 → 内核的全局配置。只搬内核要用的那部分：shell、fallback_model、
/// budget_tokens、mcp_servers、temperature 由 daemon 自己消费（会话默认值、
/// MCP 对齐、探测），内核看不到它们
pub(crate) fn agent_settings(s: &settings::AgentSettings) -> AgentSettings {
    let settings::AgentSettings {
        default_model,
        max_tokens,
        max_sub_agents,
        idle_timeout_secs,
        reasoning_effort,
        thinking_enabled,
        thinking_budget,
        custom_headers,
        hooks,
        providers,
        context_limits,
        context_policy,
        temperature: _,
        shell: _,
        fallback_model: _,
        budget_tokens: _,
        mcp_servers: _,
        profile: _,
    } = s;
    AgentSettings {
        default_model: default_model.clone(),
        max_tokens: *max_tokens,
        max_sub_agents: *max_sub_agents,
        idle_timeout_secs: *idle_timeout_secs,
        reasoning_effort: reasoning_effort.clone(),
        thinking_enabled: *thinking_enabled,
        thinking_budget: *thinking_budget,
        custom_headers: custom_headers.clone(),
        hooks: hooks.iter().map(hook).collect(),
        providers: providers.iter().map(provider).collect(),
        context_limits: context_limits_view(context_limits),
        context_policy: context_policy_view(context_policy),
    }
}

/// providers 条目 → 端点的内核形状
pub(crate) fn provider(info: &settings::ProviderInfo) -> ProviderInfo {
    let settings::ProviderInfo {
        id,
        name,
        base_url,
        wire,
        api_key,
        env_key,
        reasoning_effort,
        thinking_enabled,
        thinking_budget,
        max_tokens,
        temperature,
        http_headers,
        env_http_headers,
        models,
        allow_empty_signature,
    } = info;
    ProviderInfo {
        id: id.clone(),
        name: name.clone(),
        base_url: base_url.clone(),
        wire: wire_api(*wire),
        api_key: api_key.clone(),
        env_key: env_key.clone(),
        reasoning_effort: reasoning_effort.clone(),
        thinking_enabled: *thinking_enabled,
        thinking_budget: *thinking_budget,
        max_tokens: *max_tokens,
        temperature: *temperature,
        http_headers: http_headers.clone(),
        env_http_headers: env_http_headers.clone(),
        models: models.iter().map(model_info).collect(),
        allow_empty_signature: *allow_empty_signature,
    }
}

/// 模型条目：两种写法各自搬，能力声明不丢
fn model_info(model: &settings::ModelInfo) -> ModelInfo {
    match model {
        settings::ModelInfo::Id(id) => ModelInfo::Id(id.clone()),
        settings::ModelInfo::Detailed { id, vision, ctx } => ModelInfo::Detailed {
            id: id.clone(),
            vision: *vision,
            ctx: *ctx,
        },
    }
}

/// 协议族三档一一对应（探测表单里的值也从这里过）
pub(crate) fn wire_api(wire: settings::WireApi) -> WireApi {
    match wire {
        settings::WireApi::Chat => WireApi::Chat,
        settings::WireApi::Responses => WireApi::Responses,
        settings::WireApi::AnthropicMessages => WireApi::AnthropicMessages,
    }
}

fn hook(config: &settings::HookConfig) -> HookConfig {
    let settings::HookConfig {
        event,
        command,
        matcher,
    } = config;
    HookConfig {
        event: match event {
            settings::HookEvent::PreToolUse => HookEvent::PreToolUse,
            settings::HookEvent::PostToolUse => HookEvent::PostToolUse,
            settings::HookEvent::Stop => HookEvent::Stop,
        },
        command: command.clone(),
        matcher: matcher.clone(),
    }
}

fn context_limits_view(limits: &settings::ContextLimits) -> ContextLimits {
    let settings::ContextLimits {
        main_max_tokens,
        sub_agent_max_tokens,
    } = limits;
    ContextLimits {
        main_max_tokens: *main_max_tokens,
        sub_agent_max_tokens: *sub_agent_max_tokens,
    }
}

fn context_policy_view(policy: &settings::ContextPolicy) -> ContextPolicy {
    let settings::ContextPolicy {
        compact_threshold,
        compact_model,
        compact_keep_tail,
        compact_max_retries,
        memory_auto_retrieve,
        include_environment,
        tool_schema_budget,
    } = policy;
    ContextPolicy {
        compact_threshold: *compact_threshold,
        compact_model: compact_model.clone(),
        compact_keep_tail: *compact_keep_tail,
        compact_max_retries: *compact_max_retries,
        memory_auto_retrieve: *memory_auto_retrieve,
        include_environment: *include_environment,
        tool_schema_budget: *tool_schema_budget,
    }
}

// ─── MCP 与语音 ───────────────────────────────────────────────

/// mcp_servers 条目 → 连接用的启动配置
pub(crate) fn mcp_server(config: &settings::McpServerConfig) -> McpServerConfig {
    let settings::McpServerConfig {
        name,
        command,
        args,
        env,
        url,
        headers,
    } = config;
    McpServerConfig {
        name: name.clone(),
        command: command.clone(),
        args: args.clone(),
        env: env.clone(),
        url: url.clone(),
        headers: headers.clone(),
    }
}

pub(crate) fn mcp_servers(configs: &[settings::McpServerConfig]) -> Vec<McpServerConfig> {
    configs.iter().map(mcp_server).collect()
}

/// audio 段 → 内核的转写配置。display name 是表单的事，内核按 id 认后端
pub(crate) fn audio_config(config: &settings::AudioConfig) -> AudioConfig {
    let settings::AudioConfig { default, providers } = config;
    AudioConfig {
        default: default.clone(),
        providers: providers
            .iter()
            .map(|provider| {
                let settings::AudioProvider {
                    id,
                    name: _,
                    wire,
                    base_url,
                    api_key,
                    env_key,
                    model,
                } = provider;
                AudioProvider {
                    id: id.clone(),
                    wire: match wire {
                        settings::AudioBackend::Openai => AudioBackend::Openai,
                        settings::AudioBackend::Local => AudioBackend::Local,
                    },
                    base_url: base_url.clone(),
                    api_key: api_key.clone(),
                    env_key: env_key.clone(),
                    model: model.clone(),
                }
            })
            .collect(),
    }
}
