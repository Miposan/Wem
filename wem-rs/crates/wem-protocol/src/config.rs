//! 全局配置契约（`wem.json`）+ 加载
//!
//! 客户端（读端口/主题/默认模型）和服务端（初始化 provider/tools/MCP）共享同一份配置。
//! 支持三层覆盖（优先级从高到低）：环境变量 → 配置文件（wem.json）→ 代码默认值。
//!
//! 【热更新】daemon 不重启也能换配置：`reload()` 重读文件并替换进程内快照，
//! agent 层的 registry/hooks 持共享引用，下一轮 turn 生效（正在跑的 turn 不中断）。
//! reload 严格校验——解析失败返回 Err 且保留旧配置（绝不静默回退默认值）；
//! 首次 load 宽松——失败回退默认值（进程起不来比配置错更糟）。

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

use serde::Deserialize;

use crate::hooks::HookConfig;
use crate::provider::ProviderInfo;

static CONFIG: OnceLock<RwLock<Arc<Config>>> = OnceLock::new();

/// 顶层配置
#[derive(Debug, Deserialize)]
#[serde(default)]
#[derive(Default)]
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

/// web_search 工具配置（Tavily）。未配置或环境变量缺 key 时 web_search 不注册。
#[derive(Debug, Clone, Deserialize)]
pub struct WebSearchConfig {
    /// 存放 Tavily API key 的环境变量名（如 TAVILY_API_KEY）
    pub env_key: String,
    /// 返回结果条数
    #[serde(default = "default_web_search_max_results")]
    pub max_results: usize,
}

fn default_web_search_max_results() -> usize { 5 }

/// Agent 子系统配置（模型路由 + 工具 + hooks + MCP）——**全局层**。
///
/// 【两级配置模型】全局（本 struct，wem.json `agent` 段）给默认值，
/// 局域（`providers[]` 的 [`ProviderInfo`]）同名字段**优先覆盖**。
/// 合并点在 `wem-core` 的 provider 构造处（`factory.rs`），一眼可查。
#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct AgentSettings {
    /// 默认模型（必须存在于某 provider 的 models 中，路由到对应端点）
    pub default_model: String,
    /// 最大输出 token（全局默认；provider 可用 `max_tokens` 覆盖——不同模型上限差异大）
    pub max_tokens: u32,
    /// 采样温度（全局默认；provider 可用 `temperature` 覆盖）
    pub temperature: f32,
    /// 思考强度全局默认（"high"/"max"；provider 同名字段优先）
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    /// 思考模式开关全局默认（provider 同名字段优先）
    #[serde(default)]
    pub thinking_enabled: Option<bool>,
    /// 思考预算全局默认（provider 同名字段优先）
    #[serde(default)]
    pub thinking_budget: Option<u32>,
    /// 全局 HTTP headers（provider 的 `http_headers` 同名字段优先）
    pub custom_headers: HashMap<String, String>,
    #[serde(default)]
    pub mcp_servers: Vec<McpServerConfig>,
    /// 生命周期 hooks（对标 Claude Code）
    #[serde(default)]
    pub hooks: Vec<HookConfig>,
    /// 多端点 provider 配置（每个含可用模型列表；空 = 启动报错，端点定义必须在配置文件）
    #[serde(default)]
    pub providers: Vec<ProviderInfo>,
    /// 上下文策略全局默认（AgentConfig.context_policy 可按 agent 覆盖）
    #[serde(default)]
    pub context_policy: crate::context::ContextPolicy,
    /// web_search 工具配置（None = 不注册 web_search；web_fetch 不受影响）
    #[serde(default)]
    pub web_search: Option<WebSearchConfig>,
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
            // thinking 类参数默认不干预（None = 不发参数，用各服务端默认行为）
            reasoning_effort: None,
            thinking_enabled: None,
            thinking_budget: None,
            custom_headers: HashMap::new(),
            mcp_servers: Vec::new(),
            hooks: Vec::new(),
            // providers 空 = 启动报错（无内置表，端点定义必须在 wem.json）
            providers: Vec::new(),
            context_policy: crate::context::ContextPolicy::default(),
            web_search: None,
        }
    }
}

const DEFAULT_CONFIG_FILE: &str = "wem.json";

/// 读当前配置快照（首次调用从文件加载；之后返回 reload 后的最新值）
pub fn load() -> Arc<Config> {
    let cell = CONFIG.get_or_init(|| RwLock::new(Arc::new(load_initial())));
    cell.read().expect("config lock poisoned").clone()
}

/// 热更新构建阶段：重读配置文件并解析（不动进程内快照）。
/// 两阶段提交的背景：全局快照替换后若下游构建（providers 等）失败，会出现
/// 「全局新配置 + 运行时旧状态」的分裂——所以调用方（hub.reload_config）
/// 必须等全部构建成功后再 commit。
pub fn read_config() -> Result<Arc<Config>, String> {
    CONFIG.get_or_init(|| RwLock::new(Arc::new(load_initial())));
    let config_path =
        std::env::var("WEM_CONFIG").unwrap_or_else(|_| DEFAULT_CONFIG_FILE.to_string());
    let content = std::fs::read_to_string(&config_path)
        .map_err(|e| format!("读取 {config_path} 失败: {e}"))?;
    let mut config: Config = serde_json::from_str(&content)
        .map_err(|e| format!("解析 {config_path} 失败: {e}"))?;
    apply_env_overrides(&mut config);
    Ok(Arc::new(config))
}

/// 热更新落盘阶段：替换进程内快照（read_config 全链路成功后调用）
pub fn commit_config(cfg: Arc<Config>) {
    let cell = CONFIG.get_or_init(|| RwLock::new(Arc::new(load_initial())));
    *cell.write().expect("config lock poisoned") = cfg;
}

/// 首次加载：宽松策略——文件缺失/解析失败回退默认值（保进程可启动）。
/// 环境变量覆盖与 reload 同路径（首次加载也要吃 WEM_PORT/WEM_DB_PATH 等）
fn load_initial() -> Config {
    let config_path =
        std::env::var("WEM_CONFIG").unwrap_or_else(|_| DEFAULT_CONFIG_FILE.to_string());
    let mut config = match std::fs::read_to_string(&config_path) {
        Ok(content) => match serde_json::from_str(&content) {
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
        Err(_) => {
            println!("📋 未找到配置文件 ({config_path}), 使用默认配置");
            Config::default()
        }
    };
    apply_env_overrides(&mut config);
    config
}

/// 环境变量覆盖（最高优先级）
fn apply_env_overrides(config: &mut Config) {
    if let Ok(port) = std::env::var("WEM_PORT")
        && let Ok(p) = port.parse::<u16>() {
            config.server.port = p;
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reload_replaces_snapshot_and_fails_safe() {
        // 全局 static 是进程级：断言全部走 read/commit 驱动（不依赖 load 的初始状态，
        // 与并行测试互不干扰；WEM_CONFIG 本测试独占）
        let dir = std::env::temp_dir().join(format!("wem_cfg_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("wem.json");
        unsafe { std::env::set_var("WEM_CONFIG", &path) };

        // m1：读取成功 + 提交 → load 读到 m1
        std::fs::write(&path, r#"{"agent":{"default_model":"m1"}}"#).unwrap();
        let cfg = read_config().unwrap();
        assert_eq!(cfg.agent.default_model, "m1");
        commit_config(cfg);
        assert_eq!(load().agent.default_model, "m1");
        // m2：换文件再走一轮
        std::fs::write(&path, r#"{"agent":{"default_model":"m2"}}"#).unwrap();
        commit_config(read_config().unwrap());
        assert_eq!(load().agent.default_model, "m2");
        // 坏 JSON：read 报错（构建阶段失败不提交）→ 快照保留 m2
        std::fs::write(&path, "{ broken").unwrap();
        assert!(read_config().is_err());
        assert_eq!(load().agent.default_model, "m2");

        unsafe { std::env::remove_var("WEM_CONFIG") };
    }
}
