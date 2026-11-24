//! 配置契约 — wem.json 的类型定义 + API key 打码约定
//!
//! 执行逻辑（文件查找、解析、快照、原子写）在 wem-daemon 的 config_file——
//! 配置文件是 daemon 的资产，客户端不读它（TUI 的连接端口走 DEFAULT_PORT，
//! 主题走自己的 tui-state.json）。本 crate 只留两端共用的类型契约。

use std::collections::HashMap;

use serde::Deserialize;

use crate::agent::hooks::HookConfig;
use crate::agent::provider::ProviderInfo;

/// 连接端口的协议常量（两端默认一致）。改端口需要 daemon 和客户端同时改：
/// daemon 侧在 `wem daemon --port` 参数，客户端侧在 WEM_PORT 环境变量
pub const DEFAULT_PORT: u16 = 6809;

/// 当前构建的默认端口：生产 = DEFAULT_PORT（对外文档口径不变），开发构建
/// 偏移一档——开发机上 dev daemon 和正式安装的 prod daemon 常常同时在跑，
/// 错开端口互不误连（dev 探活连上旧 prod daemon 是最难排查的一类错乱）。
/// WEM_PORT 仍然覆盖一切
pub fn default_port() -> u16 {
    if crate::paths::is_dev() {
        DEFAULT_PORT + 1
    } else {
        DEFAULT_PORT
    }
}

/// 顶层配置
#[derive(Debug, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub server: ServerConfig,
    pub database: DatabaseConfig,
    pub agent: AgentSettings,
    /// 语音识别（ASR）provider 配置（audio 段；缺省无语音能力）
    pub audio: crate::agent::audio::AudioConfig,
}

/// 服务端监听配置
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

/// 单个 MCP server 的启动配置
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    /// stdio 形态的命令（url 为空时必填）
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// HTTP 形态：Streamable HTTP 端点（Some 时忽略 command/args/env）
    #[serde(default)]
    pub url: Option<String>,
}

/// web_search 工具配置（Tavily）。未配置或环境变量缺 key 时 web_search 不注册
#[derive(Debug, Clone, Deserialize)]
pub struct WebSearchConfig {
    /// 存放 Tavily API key 的环境变量名
    pub env_key: String,
    /// 返回结果条数
    #[serde(default = "default_web_search_max_results")]
    pub max_results: usize,
}

fn default_web_search_max_results() -> usize {
    5
}

fn default_idle_timeout_secs() -> u64 {
    300
}

/// Agent 子系统配置（模型路由 + 工具 + hooks + MCP）——全局层。
/// 两级配置模型：全局（本 struct，wem.json 的 agent 段）给默认值，
/// 局域（providers[] 的 ProviderInfo）同名字段优先覆盖，
/// 合并点在 wem-core 的 agent::endpoints（build_registry）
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
    /// 上下文窗口额度由 `context_limits` 单独控制。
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
    pub context_limits: crate::agent::context::ContextLimits,
    /// 上下文策略全局默认（AgentConfig.context_policy 可按 agent 覆盖）
    #[serde(default)]
    pub context_policy: crate::agent::context::ContextPolicy,
    /// web_search 配置（None = 不注册）
    #[serde(default)]
    pub web_search: Option<WebSearchConfig>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_PORT,
            host: "0.0.0.0".to_string(),
            cors_origin: String::new(),
        }
    }
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        // 固定放数据根：不管 daemon 从哪个目录被启动都读写同一个库
        // （否则 TUI 拉起的 daemon 和桌面端拉起的会各建各的库）
        Self {
            path: crate::paths::default_db_path()
                .to_string_lossy()
                .into_owned(),
        }
    }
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
            context_limits: crate::agent::context::ContextLimits::default(),
            context_policy: crate::agent::context::ContextPolicy::default(),
            web_search: None,
        }
    }
}

// ─── API key 打码契约 ─────────────────────────────────────────

/// 打码 key 的前缀标记。配置读出时 api_key 被换成 *** + 尾 4 位（原文不出
/// daemon）；表单原样传回 = 未修改，daemon 按此还原旧值
pub const MASKED_KEY_PREFIX: &str = "***";

/// 是否为打码值（未修改的回传形态）
pub fn is_masked_key(key: &str) -> bool {
    key.starts_with(MASKED_KEY_PREFIX)
}

#[cfg(test)]
mod tests {
    use super::Config;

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
}
