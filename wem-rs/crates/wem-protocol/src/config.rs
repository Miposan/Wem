//! 配置契约 — wem.json 的类型定义 + API key 打码约定
//!
//! 执行逻辑（文件查找、解析、快照、原子写）在 wem-daemon 的 config_file——
//! 配置文件是 daemon 的资产，客户端不读它（TUI 的连接端口走 DEFAULT_PORT，
//! 主题走自己的 tui-state.json）。本 crate 只留两端共用的类型契约。

use std::collections::HashMap;

use serde::Deserialize;
use ts_rs::TS;

use crate::agent::hooks::HookConfig;
use crate::agent::provider::ProviderInfo;

/// 连接端口的协议常量（两端默认一致）。改端口需要 daemon 和客户端同时改：
/// daemon 侧在 wem daemon --port 参数，客户端侧在 WEM_PORT 环境变量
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
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, TS)]
pub struct McpServerConfig {
    pub name: String,
    /// stdio 形态的命令（url 为空时必填）
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// stdio 形态的子进程环境变量。值支持 ${VAR} 取环境变量，连接时才展开
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// HTTP 形态：Streamable HTTP 端点（Some 时忽略 command/args/env）
    #[serde(default)]
    pub url: Option<String>,
    /// HTTP 形态的额外请求头（托管型 server 的鉴权头等）；stdio 形态忽略。
    /// 值支持 ${VAR} 取环境变量，同样只在建立连接时展开——明文 token 不必落盘
    #[serde(default)]
    pub headers: HashMap<String, String>,
}

/// MCP server 列表的合法性。写配置前调用：非法输入在落盘之前退回表单，
/// 而不是写进文件后连接时才炸（那时用户只看得到「连不上」）。
///
/// 每条规则各有它挡的东西：名字空 → 工具名拼不出归属；名字含 __ 或 : → 工具名
/// 是 mcp__{server}__{tool}、来源标识是 mcp:{server}，分隔符出现在 server 名里
/// 就反推不了是哪个 server（agent.mcp.status 的失败原因会挂到别人的键上）；
/// 既没 url 也没 command → 两种形态都建不了连接；头名不合 token 规则 → HTTP
/// 客户端会拒收整条请求；env 名不合同一条规则 → 表单的 KEY=VALUE 行切不出键名，
/// 子进程也未必收得下
pub fn validate_mcp_servers(servers: &[McpServerConfig]) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    for server in servers {
        let name = server.name.trim();
        if name.is_empty() {
            return Err("MCP server 的名字不能为空".to_string());
        }
        if server.name.contains("__") {
            return Err(format!(
                "MCP server 名字不能含 __（工具名按 mcp__{{server}}__{{tool}} 拼）: {}",
                server.name
            ));
        }
        if server.name.contains(':') {
            return Err(format!(
                "MCP server 名字不能含 :（来源标识按 mcp:{{server}} 拼，冒号会让失败原因挂到别人的键上）: {}",
                server.name
            ));
        }
        if !seen.insert(name) {
            return Err(format!("MCP server 重名: {name}"));
        }
        match &server.url {
            Some(url) if !is_http_url(url) => {
                return Err(format!(
                    "MCP server '{name}' 的 url 必须是 http:// 或 https:// 地址: {url}"
                ));
            }
            None if server.command.trim().is_empty() => {
                return Err(format!(
                    "MCP server '{name}' 既没有 url（HTTP 形态）也没有 command（stdio 形态）"
                ));
            }
            _ => {}
        }
        for key in server.headers.keys() {
            if !is_token_name(key) {
                return Err(format!(
                    "MCP server '{name}' 的 headers 键不是合法头名: {key}"
                ));
            }
        }
        for key in server.env.keys() {
            if !is_token_name(key) {
                return Err(format!(
                    "MCP server '{name}' 的 env 键名不合法（不能为空、不能含空格或 =）: {key}"
                ));
            }
        }
    }
    Ok(())
}

/// http(s) 且带主机名——只认 scheme 不够，"https://" 后面空着照样连不上
fn is_http_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if !matches!(scheme, "http" | "https") {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !authority.is_empty()
}

/// 合法名字 = RFC 9110 的 token（字母数字与 !#$%&'*+-.^_`|~）。header 名与
/// env 名共用这一条：两者都是 KEY=VALUE 里的键，空格与 = 在表单里切不开；
/// 名字与取值分开管，值在连接时按展开后的结果校验
fn is_token_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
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

/// 打码 key 的前缀标记。配置读出时被换成 *** + 尾 4 位（原文不出 daemon）；
/// 表单原样传回 = 未修改，daemon 按此还原旧值。provider 的 api_key 与 MCP
/// server 的 env / headers 值共用这一套
pub const MASKED_KEY_PREFIX: &str = "***";

/// 是否为打码值（未修改的回传形态）
pub fn is_masked_key(key: &str) -> bool {
    key.starts_with(MASKED_KEY_PREFIX)
}

#[cfg(test)]
mod tests {
    use super::{Config, McpServerConfig, validate_mcp_servers};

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

        let servers = &config.agent.mcp_servers;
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

    fn server(json: serde_json::Value) -> McpServerConfig {
        serde_json::from_value(json).expect("parse one mcp server")
    }

    #[test]
    fn validate_accepts_both_forms() {
        let servers = vec![
            server(serde_json::json!({
                "name": "local",
                "command": "npx",
                "args": ["-y", "x"],
                "env": { "GITHUB_TOKEN": "${T}", "LOG_LEVEL": "debug" }
            })),
            server(serde_json::json!({
                "name": "hosted",
                "url": "https://mcp.example.com/mcp",
                "headers": { "Authorization": "Bearer t", "X-Api-Key": "k" }
            })),
        ];
        assert_eq!(validate_mcp_servers(&servers), Ok(()));
    }

    /// 每条规则都要能单独报错：错误文案指名是哪个 server、哪一条不成立
    #[test]
    fn validate_rejects_illegal_servers() {
        let cases = [
            (
                serde_json::json!({ "name": "  ", "command": "npx" }),
                "名字不能为空",
            ),
            (
                serde_json::json!({ "name": "my__server", "command": "npx" }),
                "不能含 __",
            ),
            // 带冒号的名字会让 mcp:{server} 反推不出 server，失败原因挂到别人的键上
            (
                serde_json::json!({ "name": "my:server", "command": "npx" }),
                "不能含 :",
            ),
            (serde_json::json!({ "name": "empty" }), "既没有 url"),
            (
                serde_json::json!({ "name": "ftp", "url": "ftp://example.com/mcp" }),
                "必须是 http:// 或 https://",
            ),
            (
                serde_json::json!({ "name": "nohost", "url": "https://" }),
                "必须是 http:// 或 https://",
            ),
            (
                serde_json::json!({
                    "name": "bad-header",
                    "url": "https://example.com/mcp",
                    "headers": { "Bad Header": "v" }
                }),
                "不是合法头名: Bad Header",
            ),
            (
                serde_json::json!({
                    "name": "bad-env",
                    "command": "npx",
                    "env": { "TO KEN": "v" }
                }),
                "env 键名不合法（不能为空、不能含空格或 =）: TO KEN",
            ),
            (
                serde_json::json!({
                    "name": "bad-env",
                    "command": "npx",
                    "env": { "TOKEN=": "v" }
                }),
                "env 键名不合法",
            ),
            (
                serde_json::json!({
                    "name": "bad-env",
                    "command": "npx",
                    "env": { "": "v" }
                }),
                "env 键名不合法",
            ),
        ];
        for (json, expected) in cases {
            let error =
                validate_mcp_servers(&[server(json.clone())]).expect_err("非法 server 必须被拒");
            assert!(error.contains(expected), "{json} → {error}");
        }
    }

    #[test]
    fn validate_rejects_duplicated_names() {
        let duplicated = vec![
            server(serde_json::json!({ "name": "dup", "command": "npx" })),
            server(serde_json::json!({ "name": "dup", "url": "https://example.com/mcp" })),
        ];
        let error = validate_mcp_servers(&duplicated).expect_err("同名必须被拒");
        assert!(error.contains("重名: dup"), "{error}");
    }
}
