//! MCP (Model Context Protocol) Client Integration
//!
//! 通过 stdio 子进程传输连接外部 MCP 服务器，发现其提供的工具，
//! 并包装为 Tool trait 实现供 AgentLoop 使用。
//!
//! ## 工作流程
//!
//! 1. McpManager::connect_all() 接收配置列表，逐个连接 MCP 服务器
//! 2. 每个服务器通过子进程（stdin/stdout）通信，使用 MCP 协议握手
//! 3. 连接成功后调用 list_all_tools() 发现可用工具
//! 4. 每个发现的工具被包装为 McpTool，名称加上 mcp__{server}__ 前缀避免冲突
//!
//! ## 使用方式
//!
//! ```rust,ignore
//! let (manager, tools) = McpManager::connect_all(&configs).await?;
//! // ToolProvider 按 server 把每组工具原子替换进 ToolRegistry
//! ```

use std::borrow::Cow;
use std::sync::Arc;

use async_trait::async_trait;
use rmcp::model::ClientInfo;
use rmcp::service::{NotificationContext, RoleClient};
use rmcp::{ClientHandler, ServiceExt};
use tokio::sync::{Mutex, mpsc};

use super::provider::{ToolProvider, ToolProviderInfo};
use super::{Tool, ToolContext, ToolResult};
use crate::config::McpServerConfig;

// ─── Discovered Tool Info ──────────────────────────────────────────

struct DiscoveredTool {
    original_name: String,
    description: String,
    input_schema: serde_json::Value,
    /// MCP destructiveHint 注解（由对方填，不可验证）——只用于收严：
    /// 为真则调用前问用户
    destructive: bool,
    /// MCP readOnlyHint 注解：为真则该工具可并发（只读在并发批里跑，
    /// 不再一轮里逐个串行等待）
    read_only: bool,
}

// ─── McpTool — Tool wrapper for an MCP remote tool ─────────────────

pub struct McpTool {
    prefixed_name: String,
    info: DiscoveredTool,
    service: Arc<McpServiceHandle>,
}

/// 外部工具名规范化：非法字符替换、过长截断加哈希后缀
/// （防不同的长名字截断后撞车）
fn sanitize_name(name: &str) -> String {
    const MAX_LEN: usize = 96;
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.chars().count() <= MAX_LEN {
        return cleaned;
    }
    let short: String = cleaned.chars().take(MAX_LEN).collect();
    let suffix = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        cleaned.hash(&mut h);
        format!("{:x}", h.finish())
    };
    format!("{short}-{}", &suffix[..8.min(suffix.len())])
}

/// 单个 server 的连接态：config 自持（断线后按需重连），None = 未连接
type RunningMcp = rmcp::service::RunningService<rmcp::RoleClient, McpChangeHandler>;

#[derive(Clone)]
struct McpChangeHandler {
    server_name: String,
    changes: mpsc::UnboundedSender<String>,
}

impl ClientHandler for McpChangeHandler {
    fn on_tool_list_changed(
        &self,
        _context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + Send + '_ {
        let _ = self.changes.send(self.server_name.clone());
        std::future::ready(())
    }

    fn get_info(&self) -> ClientInfo {
        ClientInfo::default()
    }
}

struct McpServiceHandle {
    config: McpServerConfig,
    inner: Mutex<Option<Arc<RunningMcp>>>,
    changes: mpsc::UnboundedSender<String>,
}

impl McpServiceHandle {
    /// 建立连接（重连与首次连接共用）。两种形态（url 优先）：
    /// HTTP（Streamable HTTP 端点）或 stdio（spawn 子进程）
    async fn connect(
        cfg: &McpServerConfig,
        handler: McpChangeHandler,
    ) -> Result<RunningMcp, String> {
        if let Some(url) = &cfg.url {
            let transport = rmcp::transport::StreamableHttpClientTransport::from_uri(url.clone());
            return handler.serve(transport).await.map_err(|e| {
                format!(
                    "initialize MCP connection to '{}' ({url}) failed: {}",
                    cfg.name, e
                )
            });
        }
        let mut cmd = tokio::process::Command::new(&cfg.command);
        cmd.args(&cfg.args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit());
        for (k, v) in &cfg.env {
            cmd.env(k, v);
        }
        let transport = rmcp::transport::child_process::TokioChildProcess::new(cmd)
            .map_err(|e| format!("spawn '{}' failed: {}", cfg.command, e))?;
        handler
            .serve(transport)
            .await
            .map_err(|e| format!("initialize MCP connection to '{}' failed: {}", cfg.name, e))
    }

    async fn discover(&self) -> Result<Vec<DiscoveredTool>, String> {
        self.ensure_connected().await?;
        let service = self.inner.lock().await.clone();
        let Some(service) = service else {
            return Err("service not connected".to_string());
        };
        discover_tools(&service).await
    }

    /// 确保连接可用：未连接则重连（重连期间持锁，并发调用自然串行等待）
    async fn ensure_connected(&self) -> Result<(), String> {
        let mut guard = self.inner.lock().await;
        if guard.is_some() {
            return Ok(());
        }
        tracing::info!("MCP server '{}' 重连中…", self.config.name);
        let handler = McpChangeHandler {
            server_name: self.config.name.clone(),
            changes: self.changes.clone(),
        };
        let service = Self::connect(&self.config, handler).await?;
        *guard = Some(Arc::new(service));
        tracing::info!("MCP server '{}' 重连成功", self.config.name);
        Ok(())
    }
}

#[async_trait]
impl Tool for McpTool {
    fn name(&self) -> &str {
        &self.prefixed_name
    }

    fn summary(&self, _args: &serde_json::Value, _result: &ToolResult) -> String {
        format!("MCP 调用 {}", self.prefixed_name)
    }

    /// 只读声明可并发（命中并发批，不再逐个串行等待）；缺省按写操作串行
    fn is_concurrency_safe(&self, _: &serde_json::Value) -> bool {
        self.info.read_only
    }

    fn description(&self) -> &str {
        &self.info.description
    }

    fn input_schema(&self) -> serde_json::Value {
        self.info.input_schema.clone()
    }

    fn prompt(&self) -> &str {
        ""
    }

    async fn execute(&self, args: serde_json::Value, _ctx: &ToolContext) -> ToolResult {
        let arguments = match args {
            serde_json::Value::Object(map) => Some(map),
            serde_json::Value::Null => None,
            other => {
                return ToolResult::error(format!(
                    "MCP tool arguments must be a JSON object, got: {}",
                    other
                ));
            }
        };

        let request = rmcp::model::CallToolRequestParam {
            name: Cow::Owned(self.info.original_name.clone()),
            arguments,
        };

        // 调用失败（传输/连接层错误）时重连一次再试——工具自身的执行错误
        // 走 Ok(call_result.is_error)，不会进这里
        let result = self.call_with_service(&request).await;
        let result = match result {
            Ok(r) => Ok(r),
            Err(first_err) => {
                tracing::warn!(
                    "MCP call '{}' failed ({}), reconnecting once…",
                    self.prefixed_name,
                    first_err
                );
                // 丢弃失效连接，重连后重试
                {
                    let mut guard = self.service.inner.lock().await;
                    *guard = None;
                }
                match self.service.ensure_connected().await {
                    Ok(()) => self.call_with_service(&request).await,
                    Err(e) => Err(format!("reconnect failed: {e}")),
                }
            }
        };

        match result {
            Ok(call_result) => {
                let text_parts: Vec<String> = call_result
                    .content
                    .iter()
                    .filter_map(|c| c.raw.as_text().map(|t| t.text.clone()))
                    .collect();

                let content = if text_parts.is_empty() {
                    serde_json::to_string(&call_result.structured_content)
                        .unwrap_or_else(|_| "(no text content)".to_string())
                } else {
                    text_parts.join("\n")
                };

                if call_result.is_error.unwrap_or(false) {
                    // 远端工具报告的失败结果：给模型标红，不是本地操作错误
                    ToolResult::soft_error(content)
                } else {
                    ToolResult::ok(content)
                }
            }
            Err(e) => ToolResult::soft_error(format!("MCP call_tool failed: {}", e)),
        }
    }
}

impl McpTool {
    /// 静态判定：destructiveHint 只用于收严——对方声明
    /// destructive 就调用前问用户；readOnlyHint 不用于放宽。注册时读一次
    pub fn verdict(&self) -> Option<crate::agent::permission::ToolVerdict> {
        self.info
            .destructive
            .then(|| crate::agent::permission::ToolVerdict::Confirm {
                reason: "MCP 工具自声明为破坏性操作（destructiveHint）".to_string(),
                allow_key: format!("{}:*", self.prefixed_name),
            })
    }
}

impl McpTool {
    /// 在当前连接上执行调用（连接须已建立；锁内取引用、锁外不持有）
    async fn call_with_service(
        &self,
        request: &rmcp::model::CallToolRequestParam,
    ) -> Result<rmcp::model::CallToolResult, String> {
        self.service.ensure_connected().await?;
        let service = self.service.inner.lock().await.clone();
        let Some(service) = service else {
            return Err("service not connected".to_string());
        };
        service
            .call_tool(request.clone())
            .await
            .map_err(|e| e.to_string())
    }
}

// ─── McpManager — Manages MCP server connections ───────────────────

pub struct McpManager {
    servers: Vec<(McpServerConfig, Arc<McpServiceHandle>)>,
    changes: mpsc::UnboundedSender<String>,
    change_rx: Mutex<Option<mpsc::UnboundedReceiver<String>>>,
}

/// 一个 MCP server 在装配面上的呈现：server 名 + 本次发现的工具。
/// ToolRegistry 按 name 替换整个来源，后续动态刷新也复用这个边界。
pub struct McpToolProvider {
    pub name: String,
    pub tools: Vec<Arc<McpTool>>,
}

impl ToolProvider for McpToolProvider {
    fn info(&self) -> ToolProviderInfo {
        ToolProviderInfo {
            id: self.name.clone(),
            origin: super::ToolOrigin::Mcp {
                server: self.name.clone(),
            },
        }
    }

    fn install(&self, registry: &super::ToolRegistry) -> Result<(), String> {
        let tools: Vec<_> = self
            .tools
            .iter()
            .map(|tool| tool.clone() as std::sync::Arc<dyn Tool>)
            .collect();
        let verdicts: Vec<_> = self.tools.iter().map(|tool| tool.verdict()).collect();
        registry.replace_mcp_tools(&self.name, tools, verdicts)?;
        Ok(())
    }
}

impl Default for McpManager {
    fn default() -> Self {
        Self::new()
    }
}

impl McpManager {
    pub fn new() -> Self {
        let (changes, change_rx) = mpsc::unbounded_channel();
        Self {
            servers: Vec::new(),
            changes,
            change_rx: Mutex::new(Some(change_rx)),
        }
    }

    /// 订阅 server 的 tools/list_changed，并原子刷新全局 ToolRegistry。
    pub fn spawn_refresh(self: Arc<Self>, registry: Arc<super::ToolRegistry>) {
        tokio::spawn(async move { self.run_refresh(registry).await });
    }

    async fn run_refresh(self: Arc<Self>, registry: Arc<super::ToolRegistry>) {
        let Some(mut changes) = self.change_rx.lock().await.take() else {
            return;
        };
        while let Some(server) = changes.recv().await {
            if let Err(error) = self.refresh_server(&server, &registry).await {
                tracing::warn!("MCP server '{server}' 工具列表刷新失败: {error}");
            }
        }
    }

    async fn refresh_server(
        &self,
        server: &str,
        registry: &super::ToolRegistry,
    ) -> Result<(), String> {
        let handle = self
            .servers
            .iter()
            .find(|(config, _)| config.name == server)
            .map(|(_, handle)| handle.clone())
            .ok_or_else(|| "server is not installed".to_string())?;
        let discovered = handle.discover().await?;
        let mut tools: Vec<Arc<dyn Tool>> = Vec::with_capacity(discovered.len());
        let mut verdicts = Vec::with_capacity(discovered.len());
        for info in discovered {
            let prefixed_name = format!("mcp__{server}__{}", sanitize_name(&info.original_name));
            let tool = Arc::new(McpTool {
                prefixed_name,
                info,
                service: handle.clone(),
            });
            verdicts.push(tool.verdict());
            tools.push(tool);
        }
        registry.replace_mcp_tools(server, tools, verdicts)
    }

    /// 连接全部配置的 MCP server（容错：单个失败记 warn 跳过，不拖垮其他
    /// server；全部失败也正常返回——只是没有 MCP 工具可用）。
    /// 工具集只在启动时固定；运行期断线由 McpTool 按需重连恢复。
    pub async fn connect_all(configs: &[McpServerConfig]) -> (Self, Vec<McpToolProvider>) {
        let mut manager = Self::new();
        let mut providers = Vec::new();

        for cfg in configs {
            match Self::connect_server(cfg, manager.changes.clone()).await {
                Ok((handle, discovered)) => {
                    let server_name = cfg.name.clone();
                    tracing::info!(
                        "MCP server '{}' connected, {} tools discovered",
                        server_name,
                        discovered.len()
                    );

                    let mut tools = Vec::new();
                    for dt in discovered {
                        let prefixed_name =
                            format!("mcp__{}__{}", server_name, sanitize_name(&dt.original_name));
                        tools.push(Arc::new(McpTool {
                            prefixed_name,
                            info: dt,
                            service: handle.clone(),
                        }));
                    }
                    providers.push(McpToolProvider {
                        name: server_name,
                        tools,
                    });

                    manager.servers.push((cfg.clone(), handle));
                }
                Err(e) => {
                    // 容错：跳过该 server，其余继续（错误已记日志，daemon 正常启动）
                    tracing::warn!(
                        "MCP server '{}' connection failed, skipped: {}",
                        cfg.name,
                        e
                    );
                }
            }
        }

        (manager, providers)
    }

    /// 首次连接：握手 + 工具发现（重连路径不走这里——工具签名已固定）
    async fn connect_server(
        cfg: &McpServerConfig,
        changes: mpsc::UnboundedSender<String>,
    ) -> Result<(Arc<McpServiceHandle>, Vec<DiscoveredTool>), String> {
        let handler = McpChangeHandler {
            server_name: cfg.name.clone(),
            changes: changes.clone(),
        };
        let service = McpServiceHandle::connect(cfg, handler).await?;
        let discovered = discover_tools(&service).await?;

        Ok((
            Arc::new(McpServiceHandle {
                config: cfg.clone(),
                inner: Mutex::new(Some(Arc::new(service))),
                changes,
            }),
            discovered,
        ))
    }
}

async fn discover_tools(service: &RunningMcp) -> Result<Vec<DiscoveredTool>, String> {
    let mcp_tools = service.list_all_tools().await.map_err(|e| e.to_string())?;
    let discovered = mcp_tools
        .into_iter()
        .map(|t| DiscoveredTool {
            original_name: t.name.to_string(),
            description: t
                .description
                .map(|d: Cow<'static, str>| d.to_string())
                .unwrap_or_default(),
            input_schema: serde_json::Value::Object((*t.input_schema).clone()),
            destructive: t
                .annotations
                .as_ref()
                .and_then(|a| a.destructive_hint)
                .unwrap_or(false),
            read_only: t
                .annotations
                .as_ref()
                .and_then(|a| a.read_only_hint)
                .unwrap_or(false),
        })
        .collect();
    Ok(discovered)
}
