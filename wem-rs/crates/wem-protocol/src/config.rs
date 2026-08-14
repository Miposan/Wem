//! 全局配置契约（`wem.json`）+ 加载
//!
//! 客户端（读端口/主题/默认模型）和服务端（初始化 provider/tools/MCP）共享同一份配置。
//! 支持三层覆盖（优先级从高到低）：环境变量 → 配置文件（wem.json）→ 代码默认值。

use std::collections::HashMap;
use std::sync::OnceLock;

use serde::Deserialize;

use crate::hooks::HookConfig;
use crate::provider::ProviderInfo;

static CONFIG: OnceLock<Config> = OnceLock::new();

/// 顶层配置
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

/// 服务端监听配置（WS/HTTP）
#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    pub port: u16,
    pub host: String,
    pub cors_origin: String,
}

/// 数据库路径
#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct DatabaseConfig {
    pub path: String,
}

/// 单个 MCP server 的启动配置（name + command + args + env）
#[derive(Debug, Clone, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
}

/// Agent 子系统配置（模型路由 + 工具 + hooks + MCP）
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
    pub hooks: Vec<HookConfig>,
    /// 多端点 provider 配置（每个含可用模型列表；空 = 用内置默认端点，对标 Codex model_providers）
    #[serde(default)]
    pub providers: Vec<ProviderInfo>,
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

/// 加载全局配置（进程内缓存，`OnceLock`）。失败时回退默认值。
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
                    eprintln!("配置文件解析失败 ({config_path}): {e}，使用默认配置");
                    Config::default()
                }
            },
            None => {
                println!("📋 未找到配置文件 ({config_path}), 使用默认配置");
                Config::default()
            }
        };

        // ─── 环境变量覆盖（最高优先级）───────────────────────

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
