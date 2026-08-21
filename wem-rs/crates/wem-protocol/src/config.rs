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
        // 固定放 ~/.wem/wem.db：不管 daemon 从哪个目录被启动，都读写同一个库。
        // （否则 TUI 启动的 daemon 和桌面端启动的 daemon 会各建各的库，数据对不上）
        Self { path: crate::paths::default_db_path().to_string_lossy().into_owned() }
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
    let config_path = crate::paths::config_path();
    let content = std::fs::read_to_string(&config_path)
        .map_err(|e| format!("读取 {} 失败: {e}", config_path.display()))?;
    let mut config: Config = serde_json::from_str(&content)
        .map_err(|e| format!("解析 {} 失败: {e}", config_path.display()))?;
    apply_env_overrides(&mut config);
    Ok(Arc::new(config))
}

/// 读配置文件原文为 JSON（配置界面用：保留文件里的全部字段，包括
/// Config 结构体还没建模的未知字段——界面编辑不应丢用户手写的内容）
pub fn read_config_value() -> Result<serde_json::Value, String> {
    let path = crate::paths::config_path();
    let content = std::fs::read_to_string(&path)
        .map_err(|e| format!("读取 {} 失败: {e}", path.display()))?;
    serde_json::from_str(&content)
        .map_err(|e| format!("解析 {} 失败: {e}", path.display()))
}

/// 写回配置文件：先按 Config 校验（保证写完 daemon 还能起来），临时文件 +
/// rename 原子落盘（写一半崩了也不会毁掉原配置）
pub fn write_config_value(v: &serde_json::Value) -> Result<(), String> {
    serde_json::from_value::<Config>(v.clone())
        .map_err(|e| format!("配置校验失败（未写入）: {e}"))?;
    // providers 空能通过反序列化（serde default），但 daemon 起不来——提前拦
    let providers_empty = v
        .get("agent")
        .and_then(|a| a.get("providers"))
        .and_then(|p| p.as_array())
        .map(|a| a.is_empty())
        .unwrap_or(false);
    if providers_empty {
        return Err("providers 不能为空（至少配置一个模型端点）".to_string());
    }
    let path = crate::paths::config_path();
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty() {
        let _ = std::fs::create_dir_all(parent);
    }
    let pretty = serde_json::to_string_pretty(v).map_err(|e| format!("序列化失败: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, pretty).map_err(|e| format!("写入临时文件失败: {e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("落盘失败: {e}"))?;
    Ok(())
}

/// 热更新落盘阶段：替换进程内快照（read_config 全链路成功后调用）
pub fn commit_config(cfg: Arc<Config>) {
    let cell = CONFIG.get_or_init(|| RwLock::new(Arc::new(load_initial())));
    *cell.write().expect("config lock poisoned") = cfg;
}

/// 首次加载：宽松策略——文件缺失/解析失败回退默认值（保进程可启动）。
/// 环境变量覆盖与 reload 同路径（首次加载也要吃 WEM_PORT/WEM_DB_PATH 等）
fn load_initial() -> Config {
    let config_path = crate::paths::config_path();
    let mut config = match std::fs::read_to_string(&config_path) {
        Ok(content) => match serde_json::from_str(&content) {
            Ok(c) => {
                tracing::info!(path = %config_path.display(), "配置文件已加载");
                c
            }
            Err(e) => {
                tracing::warn!(path = %config_path.display(), error = %e, "配置文件解析失败，使用默认配置");
                Config::default()
            }
        },
        Err(_) => {
            tracing::info!(path = %config_path.display(), "未找到配置文件，使用默认配置");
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

// ─── API key 打码契约 ─────────────────────────────────────────

/// 打码 key 的前缀标记。配置读出时 api_key 被换成 *** + 尾 4 位（原文不出
/// daemon）；表单原样传回 = 未修改，daemon 按此还原旧值。三处判断共用：
/// daemon 的还原逻辑（agent_rpc）和 TUI 表单的「已保存」提示
pub const MASKED_KEY_PREFIX: &str = "***";

/// 是否为打码值（未修改的回传形态）
pub fn is_masked_key(key: &str) -> bool {
    key.starts_with(MASKED_KEY_PREFIX)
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
