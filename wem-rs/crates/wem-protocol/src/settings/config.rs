//! wem.json 的顶层形状：数据库、agent 段、语音段

use std::collections::HashMap;

use serde::Deserialize;

use super::audio::AudioConfig;
use super::context::{ContextLimits, ContextPolicy};
use super::hooks::HookConfig;
use super::mcp::McpServerConfig;
use super::provider::ProviderInfo;

/// 顶层配置
#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub database: DatabaseConfig,
    pub agent: AgentSettings,
    /// 语音识别（ASR）provider 配置（audio 段；缺省无语音能力）
    pub audio: AudioConfig,
}

/// 数据库路径
// 缺省是空串：数据根是本机的约定（wem-layout），不是配置文件的形状。空路径由 daemon
// 解析后补成数据根下的 wem.db（config/file 的 apply_defaults），所以配置文件不写
// database.path 也照样落在同一个库上
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct DatabaseConfig {
    pub path: String,
}

fn default_idle_timeout_secs() -> u64 {
    300
}

/// Agent 子系统配置（模型路由 + 工具 + hooks + MCP）——全局层。
/// 两级配置模型：全局（本 struct，wem.json 的 agent 段）给默认值，
/// 局域（providers[] 的 ProviderInfo）同名字段优先覆盖，
/// 合并点在 wem-agent 的 agent/endpoints（build_registry）
#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct AgentSettings {
    /// 默认模型（必须存在于某 provider 的 models 中）
    pub default_model: String,
    /// 最大输出 token（全局默认；provider 可用 max_tokens 覆盖）
    pub max_tokens: u32,
    /// 主 agent 名下的子 agent 池上限（待机 + 休眠都算；到顶新建需先释放；默认 10）
    pub max_sub_agents: usize,
    /// 子 agent 空闲多久自动休眠（秒；checkpoint 到磁盘释放内存；默认 300）
    #[serde(default = "default_idle_timeout_secs")]
    pub idle_timeout_secs: u64,
    /// 采样温度（全局默认；provider 可用 temperature 覆盖）
    pub temperature: f32,
    /// shell 可执行文件覆盖（如 "pwsh"、"bash"、"cmd"；缺省 = Windows 的
    /// powershell / Unix 的 sh）。按解释器家族选择启动模板和语法提示；
    /// 变更需重启 daemon。
    #[serde(default)]
    pub shell: Option<String>,
    /// 容灾备选模型（主模型重试耗尽后切它重试一次；缺省 = 无备选）。
    /// 代理经标准环境变量（HTTP_PROXY/HTTPS_PROXY/ALL_PROXY）自动生效
    #[serde(default)]
    pub fallback_model: Option<String>,
    /// 单次 Run 的 input+output 累计硬上限；缺省 = 不限。
    /// 上下文窗口额度由 context_limits 单独控制。
    #[serde(default)]
    pub budget_tokens: Option<u64>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub thinking_enabled: Option<bool>,
    #[serde(default)]
    pub thinking_budget: Option<u32>,
    /// 全局 HTTP headers（provider 的 http_headers 同名字段优先）
    pub custom_headers: HashMap<String, String>,
    #[serde(default)]
    pub mcp_servers: Vec<McpServerConfig>,
    /// 生命周期 hooks
    #[serde(default)]
    pub hooks: Vec<HookConfig>,
    /// 多端点 provider 配置（空 = daemon 启动报错）
    #[serde(default)]
    pub providers: Vec<ProviderInfo>,
    /// 主/子 Agent 的上下文额度；未设置时跟随模型窗口。
    #[serde(default)]
    pub context_limits: ContextLimits,
    /// 上下文策略全局默认（AgentConfig.context_policy 可按 agent 覆盖）
    #[serde(default)]
    pub context_policy: ContextPolicy,
}

impl Default for AgentSettings {
    fn default() -> Self {
        Self {
            default_model: String::new(),
            max_tokens: 16384,
            max_sub_agents: 10,
            idle_timeout_secs: 300,
            temperature: 0.3,
            shell: None,
            fallback_model: None,
            budget_tokens: None,
            reasoning_effort: None,
            thinking_enabled: None,
            thinking_budget: None,
            custom_headers: HashMap::new(),
            mcp_servers: Vec::new(),
            hooks: Vec::new(),
            providers: Vec::new(),
            context_limits: ContextLimits::default(),
            context_policy: ContextPolicy::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Config, McpServerConfig};

    #[test]
    fn context_limits_are_optional_and_role_specific() {
        let config: Config = serde_json::from_str(
            r#"{
                "agent": {
                    "context_limits": {
                        "main_max_tokens": 200000,
                        "sub_agent_max_tokens": 100000
                    }
                }
            }"#,
        )
        .expect("parse context limits");

        assert_eq!(config.agent.context_limits.main_max_tokens, Some(200_000));
        assert_eq!(
            config.agent.context_limits.sub_agent_max_tokens,
            Some(100_000)
        );
    }

    #[test]
    fn missing_context_limits_follow_the_model_window() {
        let config: Config = serde_json::from_str("{}").expect("parse defaults");

        assert_eq!(config.agent.context_limits.main_max_tokens, None);
        assert_eq!(config.agent.context_limits.sub_agent_max_tokens, None);
    }

    #[test]
    fn mcp_http_headers_are_optional_and_parsed() {
        let config: Config = serde_json::from_str(
            r#"{
                "agent": {
                    "mcp_servers": [
                        {
                            "name": "hosted",
                            "url": "https://mcp.example.com/mcp",
                            "headers": { "Authorization": "Bearer ${MCP_TOKEN}" }
                        },
                        { "name": "local", "command": "npx" }
                    ]
                }
            }"#,
        )
        .expect("parse mcp servers");

        let servers: &Vec<McpServerConfig> = &config.agent.mcp_servers;
        assert_eq!(
            servers[0].headers,
            [(
                "Authorization".to_string(),
                "Bearer ${MCP_TOKEN}".to_string()
            )]
            .into_iter()
            .collect()
        );
        // 没写 headers 的老配置照旧解析
        assert!(servers[1].headers.is_empty());
    }
}
