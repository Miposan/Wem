//! 全局配置管理
//!
//! 支持三层配置覆盖（优先级从高到低）：
//! 1. 环境变量
//! 2. 配置文件（wem.json）
//! 3. 代码默认值

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::OnceLock;

static CONFIG: OnceLock<Config> = OnceLock::new();

#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct Config {
    pub server: ServerConfig,
    pub database: DatabaseConfig,
    pub agent: AgentSettings,
    /// TUI 配色方案名（tokyo-night / catppuccin-mocha / nord / gruvbox-dark / one-dark）
    #[serde(default)]
    pub theme: String,
}

#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    pub port: u16,
    pub host: String,
    pub cors_origin: String,
}

#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct DatabaseConfig {
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct AgentSettings {
    /// 默认模型（必须存在于某 provider 的 models 中，路由到对应端点）
    pub default_model: String,
    pub max_tokens: u32,
    pub temperature: f32,
    pub custom_headers: HashMap<String, String>,
    #[serde(default)]
    pub mcp_servers: Vec<McpServerConfig>,
    /// 生命周期 hooks（对标 Claude Code）
    #[serde(default)]
    pub hooks: Vec<crate::agent::hooks::HookConfig>,
    /// 多端点 provider 配置（每个含可用模型列表；空 = 用内置默认端点，对标 Codex model_providers）
    #[serde(default)]
    pub providers: Vec<crate::agent::provider::provider_info::ProviderInfo>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            server: ServerConfig::default(),
            database: DatabaseConfig::default(),
            agent: AgentSettings::default(),
            theme: String::new(), // 空 = TUI 默认（tokyo-night）
        }
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            port: 6809,
            host: "0.0.0.0".to_string(),
            cors_origin: String::new(),
        }
    }
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        Self { path: "wem-data/wem.db".to_string() }
    }
}

impl Default for AgentSettings {
    fn default() -> Self {
        Self {
            default_model: "deepseek-v4-flash[1M]".to_string(),
            max_tokens: 16384,
            temperature: 0.3,
            custom_headers: HashMap::new(),
            mcp_servers: Vec::new(),
            hooks: Vec::new(),
            // providers 空 = 启动时用内置默认端点（含 default_model 的）
            providers: Vec::new(),
        }
    }
}

const DEFAULT_CONFIG_FILE: &str = "wem.json";

pub fn load() -> &'static Config {
    CONFIG.get_or_init(|| {
        let config_path =
            std::env::var("WEM_CONFIG").unwrap_or_else(|_| DEFAULT_CONFIG_FILE.to_string());
        let file_content = std::fs::read_to_string(&config_path).ok();

        let mut config: Config = match file_content {
            Some(content) => match serde_json::from_str(&content) {
                Ok(c) => {
                    // 静默模式（KB CLI 等脚本场景）：不打印启动日志
                    if std::env::var("WEM_QUIET").is_err() {
                        println!("📋 配置文件已加载: {}", config_path);
                    }
                    c
                }
                Err(e) => {
                    tracing::warn!("  配置文件解析失败 ({}): {}，使用默认配置", config_path, e);
                    Config::default()
                }
            },
            None => {
                println!("📋 未找到配置文件 ({}), 使用默认配置", config_path);
                Config::default()
            }
        };

        if let Ok(port) = std::env::var("WEM_PORT") {
            if let Ok(p) = port.parse::<u16>() {
                config.server.port = p;
            }
        }
        if let Ok(host) = std::env::var("WEM_HOST") {
            config.server.host = host;
        }
        if let Ok(origin) = std::env::var("WEM_CORS_ORIGIN") {
            config.server.cors_origin = origin;
        }
        if let Ok(path) = std::env::var("WEM_DB_PATH") {
            config.database.path = path;
        }
        if let Ok(model) = std::env::var("WEM_DEFAULT_MODEL") {
            config.agent.default_model = model;
        }
        config
    })
}
