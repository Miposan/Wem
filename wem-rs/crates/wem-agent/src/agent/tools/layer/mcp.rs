//! MCP (Model Context Protocol) Client Integration
//!
//! 通过 stdio 子进程传输连接外部 MCP 服务器，发现其提供的工具，
//! 并包装为 Tool trait 实现供 AgentLoop 使用。
//!
//! ## 工作流程
//!
//! 1. McpManager::sync() 让已连接的 server 集合与配置对齐：daemon 启动和
//!    配置热重载走同一个入口，新加的连接并装进注册表，删掉的断开并移出
//! 2. 每个 server 通过子进程（stdin/stdout）或 HTTP 通信，使用 MCP 协议握手
//! 3. 连接成功后调用 list_all_tools() 发现可用工具
//! 4. 每个发现的工具被包装为 McpTool，名称加上 mcp{server} 前缀避免冲突
//! 5. server 推来 tools/list_changed 时，按 server 把整组工具原子替换进注册表

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use rmcp::model::ClientInfo;
use rmcp::service::{NotificationContext, RoleClient};
use rmcp::{ClientHandler, ServiceExt};
use tokio::sync::{Mutex, mpsc};
use wem_protocol::config::McpServerConfig;

use crate::agent::source_id::SourceId;

use super::{context::ToolContext, interface::Tool, result::ToolResult};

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

// ─── 连接前的取值展开 ──────────────────────────────────────────────

/// 配置里的 ${VAR} 展开。lookup 返回 None = 变量没设。
///
/// 缺变量返回错误而不是空串：空串会静默变成 "Bearer " 这样的废值打到远端，
/// 拿回来的是 401，而不是「你没配 MCP_TOKEN」——排查要绕一大圈。
/// ${} 不算占位符，原样保留
fn expand_env(value: &str, lookup: impl Fn(&str) -> Option<String>) -> Result<String, String> {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        let Some(offset) = rest[start..].find('}') else {
            break;
        };
        let name = &rest[start + 2..start + offset];
        if name.is_empty() {
            out.push_str(&rest[..start + 2]);
            rest = &rest[start + 2..];
            continue;
        }
        out.push_str(&rest[..start]);
        let Some(found) = lookup(name) else {
            return Err(format!("缺环境变量 {name}"));
        };
        out.push_str(&found);
        rest = &rest[start + offset + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// 按配置建 HTTP 客户端。自定义头挂在客户端上：rmcp 的 Streamable HTTP
/// transport 每次请求（握手、调用、删会话）都用这个客户端，default_headers
/// 因而对全部请求生效——transport 自己的 config 只认一个 bearer 的
/// auth_header，装不下任意头。
///
/// 不复用 web 工具共用的那个客户端：它拦私网/环回地址（防 SSRF），而 MCP
/// server 常常就跑在本机
fn http_client(headers: &HashMap<String, String>) -> Result<reqwest::Client, String> {
    use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
    let mut map = HeaderMap::with_capacity(headers.len());
    for (name, value) in headers {
        let header = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| format!("headers 的键不是合法头名: {name}"))?;
        let value =
            expand_env(value, process_env).map_err(|error| format!("headers[{name}]: {error}"))?;
        let value = HeaderValue::from_str(&value)
            .map_err(|_| format!("headers[{name}] 的值不能出现在请求头里（含换行等控制字符？）"))?;
        map.insert(header, value);
    }
    reqwest::Client::builder()
        .default_headers(map)
        .build()
        .map_err(|error| format!("构建 MCP HTTP 客户端失败: {error}"))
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
    /// 配置里已删掉这个 server。旧工具快照里的调用可能还会找到这里，
    /// 退役后不再重连——否则一次迟到的调用能把刚卸掉的子进程重新拉起来
    retired: AtomicBool,
}

impl McpServiceHandle {
    /// 建立连接（重连与首次连接共用）。两种形态（url 优先）：
    /// HTTP（Streamable HTTP 端点）或 stdio（spawn 子进程）。
    /// env / headers 的值在这里才展开 ${VAR}——配置里保持占位符原文
    async fn connect(
        cfg: &McpServerConfig,
        handler: McpChangeHandler,
    ) -> Result<RunningMcp, String> {
        if let Some(url) = &cfg.url {
            let transport = rmcp::transport::StreamableHttpClientTransport::with_client(
                http_client(&cfg.headers)?,
                rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig::with_uri(
                    url.clone(),
                ),
            );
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
            let v = expand_env(v, process_env).map_err(|error| format!("env[{k}]: {error}"))?;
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
        if self.retired.load(Ordering::Acquire) {
            return Err("MCP server was removed from config".to_string());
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

    fn retire(&self) {
        self.retired.store(true, Ordering::Release);
    }

    /// 断开连接。显式取消要拿到所有权；有调用正握着连接时只放手，
    /// 最后一个持有者放下后传输关闭，子进程读到 EOF 退出
    async fn disconnect(&self) {
        let running = self
            .inner
            .lock()
            .await
            .take()
            .and_then(|service| Arc::try_unwrap(service).ok());
        if let Some(running) = running {
            let _ = running.cancel().await;
        }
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

/// MCP server 的连接管理：每个 server 一份连接态，按配置对齐，
/// 并把发现到的工具整组装进注册表。
pub struct McpManager {
    /// 已连接的 server。只在启动对齐、热重载和清单刷新时读写；
    /// 网络等待一律在锁外
    servers: RwLock<Vec<(McpServerConfig, Arc<McpServiceHandle>)>>,
    changes: mpsc::UnboundedSender<String>,
    change_rx: Mutex<Option<mpsc::UnboundedReceiver<String>>>,
    /// 文件监听与配置界面可能同时触发重载：对齐串行执行，
    /// 后到的按先到的结果重新算方案
    syncing: Mutex<()>,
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
            servers: RwLock::new(Vec::new()),
            changes,
            change_rx: Mutex::new(Some(change_rx)),
            syncing: Mutex::new(()),
        }
    }

    /// 订阅 server 的 tools/list_changed，并原子刷新全局 ToolRegistry。
    pub fn spawn_refresh(self: Arc<Self>, registry: Arc<super::registry::ToolRegistry>) {
        tokio::spawn(async move { self.run_refresh(registry).await });
    }

    async fn run_refresh(self: Arc<Self>, registry: Arc<super::registry::ToolRegistry>) {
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
        registry: &super::registry::ToolRegistry,
    ) -> Result<(), String> {
        let handle = {
            let servers = self.servers.read().unwrap_or_else(|e| e.into_inner());
            servers
                .iter()
                .find(|(config, _)| config.name == server)
                .map(|(_, handle)| handle.clone())
        }
        .ok_or_else(|| "server is not installed".to_string())?;
        let discovered = handle.discover().await?;
        let (tools, verdicts) = build_tools(server, &handle, discovered);
        registry.replace_mcp_tools(server, tools, verdicts)
    }

    /// 让已连接的 server 集合与配置对齐。daemon 启动（此时一个都没连）与
    /// 配置热重载共用这一个入口：
    /// - 配置里删掉的：断开，整组工具移出注册表
    /// - 配置变了的：先按上面断开，再按新配置重连
    /// - 新加的：连接并装进注册表
    /// - 没变的：原样保留，连接不动
    ///
    /// 单个 server 失败不影响其余，返回没对齐成功的 server 与原因
    pub async fn sync(
        &self,
        desired: &[McpServerConfig],
        registry: &super::registry::ToolRegistry,
    ) -> Vec<(String, String)> {
        let _serial = self.syncing.lock().await;
        let current: Vec<McpServerConfig> = self
            .servers
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(config, _)| config.clone())
            .collect();
        let plan = plan_sync(&current, desired);

        for name in &plan.remove {
            self.remove_server(name, registry).await;
        }
        // 目录（source_get / 来源列表）要能说出这个源为什么不可用——模型没有
        // 界面，看不到 daemon 日志。逐源更新：只动这一次对齐碰过的 server
        for (server, reason) in &plan.failures {
            registry.set_source_failure(&SourceId::mcp(server.as_str()), Some(reason.clone()));
        }
        let mut failures = plan.failures;
        for config in &plan.connect {
            let reason = match self.install_server(config, registry).await {
                Ok(()) => None,
                Err(error) => {
                    tracing::warn!(
                        "MCP server '{}' connection failed, skipped: {error}",
                        config.name
                    );
                    failures.push((config.name.clone(), error.clone()));
                    Some(error)
                }
            };
            registry.set_source_failure(&SourceId::mcp(config.name.as_str()), reason);
        }
        // 配置里不再有的 server：原因跟着走。它可能从没装成过（不在已连接的
        // 清单里），走不到上面那条移除路径
        for source in registry.source_failures().into_keys() {
            if !desired
                .iter()
                .any(|config| SourceId::mcp(config.name.as_str()) == source)
            {
                registry.set_source_failure(&source, None);
            }
        }
        failures
    }

    /// 断开并移除一个 server。先退役再断开：旧工具快照里的调用不会把它
    /// 重连回来；最后才把整组工具移出注册表
    async fn remove_server(&self, name: &str, registry: &super::registry::ToolRegistry) {
        let handle = {
            let mut servers = self.servers.write().unwrap_or_else(|e| e.into_inner());
            let Some(index) = servers.iter().position(|(config, _)| config.name == name) else {
                return;
            };
            servers.remove(index).1
        };
        handle.retire();
        handle.disconnect().await;
        registry.remove_origin(&super::registry::ToolOrigin::Mcp {
            server: name.to_string(),
        });
        tracing::info!("MCP server '{name}' disconnected and removed");
    }

    /// 按配置新建一个 server：握手、发现工具、整组装进注册表。
    /// 装不进去（例如与别的来源重名）就连忙断开，不留一个连着却用不上的进程
    async fn install_server(
        &self,
        config: &McpServerConfig,
        registry: &super::registry::ToolRegistry,
    ) -> Result<(), String> {
        let (handle, discovered) = Self::connect_server(config, self.changes.clone()).await?;
        let count = discovered.len();
        let (tools, verdicts) = build_tools(&config.name, &handle, discovered);
        if let Err(error) = registry.replace_mcp_tools(&config.name, tools, verdicts) {
            handle.retire();
            handle.disconnect().await;
            return Err(error);
        }
        tracing::info!(
            "MCP server '{}' connected, {count} tools discovered",
            config.name
        );
        self.servers
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push((config.clone(), handle));
        Ok(())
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
                retired: AtomicBool::new(false),
            }),
            discovered,
        ))
    }
}

/// 把一次发现的结果包成注册表要的形状：工具与风险提示一一对应
fn build_tools(
    server: &str,
    handle: &Arc<McpServiceHandle>,
    discovered: Vec<DiscoveredTool>,
) -> (
    Vec<Arc<dyn Tool>>,
    Vec<Option<crate::agent::permission::ToolVerdict>>,
) {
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
    (tools, verdicts)
}

/// 对齐方案。只由两个事实推出，不碰连接：现在连着哪些、配置要哪些
#[derive(Debug, Default, PartialEq, Eq)]
struct SyncPlan {
    /// 要断开的：配置里删掉的，或配置变了的（后者随后按新配置重连）
    remove: Vec<String>,
    /// 要新建连接的：新加的，或配置变了的
    connect: Vec<McpServerConfig>,
    /// 配置自身有问题、对齐不了的
    failures: Vec<(String, String)>,
}

fn plan_sync(current: &[McpServerConfig], desired: &[McpServerConfig]) -> SyncPlan {
    // 同名出现多次的配置没法判断该连哪一份：已有的断开，新的不连，报给调用方
    let mut duplicated = HashSet::new();
    let mut seen = HashSet::new();
    for config in desired {
        if !seen.insert(config.name.as_str()) {
            duplicated.insert(config.name.as_str());
        }
    }

    let mut plan = SyncPlan::default();
    for config in current {
        let unchanged = desired.iter().any(|wanted| wanted == config);
        if !unchanged || duplicated.contains(config.name.as_str()) {
            plan.remove.push(config.name.clone());
        }
    }
    for config in desired {
        if duplicated.contains(config.name.as_str()) {
            continue;
        }
        let unchanged = current.iter().any(|installed| installed == config);
        if !unchanged {
            plan.connect.push(config.clone());
        }
    }
    for name in duplicated {
        plan.failures
            .push((name.to_string(), "配置里同名出现多次".to_string()));
    }
    plan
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn config(name: &str, args: &[&str]) -> McpServerConfig {
        McpServerConfig {
            name: name.to_string(),
            command: "run-mcp".to_string(),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            env: HashMap::new(),
            url: None,
            headers: HashMap::new(),
        }
    }

    #[test]
    fn unchanged_servers_are_left_alone() {
        let a = config("a", &["--x"]);
        assert_eq!(
            plan_sync(std::slice::from_ref(&a), std::slice::from_ref(&a)),
            SyncPlan::default()
        );
    }

    #[test]
    fn changed_server_is_reconnected_with_the_new_config() {
        let old = config("a", &["--old"]);
        let new = config("a", &["--new"]);
        let plan = plan_sync(std::slice::from_ref(&old), std::slice::from_ref(&new));
        assert_eq!(plan.remove, vec!["a".to_string()]);
        assert_eq!(plan.connect, vec![new]);
        assert!(plan.failures.is_empty());
    }

    #[test]
    fn added_and_removed_servers_follow_the_config() {
        let a = config("a", &[]);
        let b = config("b", &[]);
        let plan = plan_sync(&[a], std::slice::from_ref(&b));
        assert_eq!(plan.remove, vec!["a".to_string()]);
        assert_eq!(plan.connect, vec![b]);
    }

    #[test]
    fn duplicated_names_are_reported_and_never_connected() {
        let a = config("a", &[]);
        let copy = a.clone();
        let plan = plan_sync(&[copy], &[a.clone(), a]);
        assert_eq!(plan.remove, vec!["a".to_string()]);
        assert!(plan.connect.is_empty());
        assert_eq!(
            plan.failures,
            vec![("a".to_string(), "配置里同名出现多次".to_string())]
        );
    }

    fn fake_env(name: &str) -> Option<String> {
        match name {
            "TOKEN" => Some("s3cret".to_string()),
            "EMPTY" => Some(String::new()),
            _ => None,
        }
    }

    #[test]
    fn expand_env_substitutes_placeholders() {
        assert_eq!(
            expand_env("Bearer ${TOKEN}", fake_env),
            Ok("Bearer s3cret".to_string())
        );
        assert_eq!(
            expand_env("${TOKEN}:${TOKEN}", fake_env),
            Ok("s3cret:s3cret".to_string())
        );
        assert_eq!(
            expand_env("no-placeholder", fake_env),
            Ok("no-placeholder".to_string())
        );
        // 变量设成空串是事实，照实展开
        assert_eq!(expand_env("${EMPTY}tail", fake_env), Ok("tail".to_string()));
        // 没闭合的 ${ 与空名字都不是占位符，原样保留
        assert_eq!(expand_env("a${TOKEN", fake_env), Ok("a${TOKEN".to_string()));
        assert_eq!(expand_env("${}", fake_env), Ok("${}".to_string()));
    }

    /// 缺变量不能静默变空串：报出缺的是哪个，server 就此连不上
    #[test]
    fn expand_env_reports_missing_variable() {
        assert_eq!(
            expand_env("Bearer ${MCP_TOKEN}", fake_env),
            Err("缺环境变量 MCP_TOKEN".to_string())
        );
    }

    /// 缺变量的 server 连不上，原因写明缺哪个变量；同一个原因在目录里查得到
    #[tokio::test]
    async fn missing_env_variable_fails_the_server_with_its_name() {
        let registry = super::super::registry::ToolRegistry::new();
        let manager = McpManager::new();
        let mut needs_token = config("needs-token", &[]);
        needs_token.env.insert(
            "MCP_TOKEN".to_string(),
            "${WEM_TEST_ABSENT_VAR}".to_string(),
        );

        let failures = manager.sync(&[needs_token], &registry).await;

        assert_eq!(
            failures,
            vec![(
                "needs-token".to_string(),
                "env[MCP_TOKEN]: 缺环境变量 WEM_TEST_ABSENT_VAR".to_string()
            )]
        );
        let view = registry
            .source_view(&SourceId::mcp("needs-token"))
            .expect("连不上的来源要出现在目录里");
        assert_eq!(view.status, crate::agent::tools::SourceStatus::NeedsConfig);
        assert_eq!(
            view.detail,
            Some("env[MCP_TOKEN]: 缺环境变量 WEM_TEST_ABSENT_VAR".to_string())
        );
    }

    /// 连不上的 server 没进已连接清单，每次对齐都会重试一次，原因随最新结果刷新；
    /// 配置里删掉之后原因也跟着走——它从没装成过，走不到「断开并移除」那条路
    #[tokio::test]
    async fn failed_server_is_retried_and_its_reason_follows_the_config() {
        let registry = super::super::registry::ToolRegistry::new();
        let manager = McpManager::new();
        let mut needs_token = config("needs-token", &[]);
        needs_token.env.insert(
            "MCP_TOKEN".to_string(),
            "${WEM_TEST_ABSENT_VAR}".to_string(),
        );

        let first = manager
            .sync(std::slice::from_ref(&needs_token), &registry)
            .await;
        assert_eq!(first.len(), 1, "{first:?}");
        let second = manager
            .sync(std::slice::from_ref(&needs_token), &registry)
            .await;
        assert_eq!(second, first, "同一份配置每次对齐都重试，原因不变");
        assert_eq!(
            registry
                .source_view(&SourceId::mcp("needs-token"))
                .and_then(|view| view.detail),
            Some("env[MCP_TOKEN]: 缺环境变量 WEM_TEST_ABSENT_VAR".to_string())
        );

        // 配置里删掉：目录里不再提它
        manager.sync(&[], &registry).await;
        assert!(
            registry
                .source_view(&SourceId::mcp("needs-token"))
                .is_none(),
            "配置里没有它了，目录里也不该提"
        );
    }

    /// 测试用的回话 server：真实子进程、真实握手。参数不同就算配置不同
    fn echo_server(name: &str, extra_args: &[&str]) -> McpServerConfig {
        let mut args =
            vec![concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/echo_mcp.mjs").to_string()];
        args.extend(extra_args.iter().map(|arg| arg.to_string()));
        McpServerConfig {
            name: name.to_string(),
            command: "node".to_string(),
            args,
            env: HashMap::new(),
            url: None,
            headers: HashMap::new(),
        }
    }

    /// 测试里用到的 handle：servers 是私有字段，同模块的测试直接读
    fn handle_of(manager: &McpManager, name: &str) -> Option<Arc<McpServiceHandle>> {
        manager
            .servers
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(config, _)| config.name == name)
            .map(|(_, handle)| handle.clone())
    }

    /// 真实链路：对齐走完握手、发现、安装、重连、移除。机器上没有 node
    /// 就跑不了这个脚本，跳过并说明
    #[tokio::test]
    async fn sync_follows_the_config_against_a_real_server() {
        let node = tokio::process::Command::new("node")
            .arg("--version")
            .output()
            .await;
        if !node.map(|output| output.status.success()).unwrap_or(false) {
            eprintln!("跳过：机器上没有 node，起不了测试用的 MCP server 脚本");
            return;
        }
        let registry = super::super::registry::ToolRegistry::new();
        let manager = McpManager::new();

        // 新加：连上并装进注册表
        let failures = manager.sync(&[echo_server("one", &[])], &registry).await;
        assert!(failures.is_empty(), "新加的 server 应连上: {failures:?}");
        let first = handle_of(&manager, "one").expect("连上后应有 handle");
        assert!(registry.get("mcp__one__echo").is_some());

        // 没变的：连接原样保留，不重连
        let failures = manager
            .sync(
                &[echo_server("one", &[]), echo_server("two", &[])],
                &registry,
            )
            .await;
        assert!(failures.is_empty(), "第二个 server 应连上: {failures:?}");
        let kept = handle_of(&manager, "one").expect("没变的 server 应保留");
        assert!(Arc::ptr_eq(&first, &kept), "配置没变的 server 不该重连");
        assert!(registry.get("mcp__two__echo").is_some());

        // 配置变了：按新配置重连，工具说明跟着变
        let failures = manager
            .sync(
                &[echo_server("one", &["--v2"]), echo_server("two", &[])],
                &registry,
            )
            .await;
        assert!(
            failures.is_empty(),
            "配置变了的 server 应重连: {failures:?}"
        );
        let description = registry
            .get("mcp__one__echo")
            .expect("重连后工具应重新装进注册表")
            .spec
            .description;
        assert!(description.contains("v2"), "应按新配置重连: {description}");
        let reconnected = handle_of(&manager, "one").expect("重连后应有 handle");
        assert!(
            !Arc::ptr_eq(&kept, &reconnected),
            "配置变了的 server 该换一个新连接"
        );

        // 删掉：断开、工具移出；旧句柄不会再把它重连回来
        let failures = manager.sync(&[echo_server("two", &[])], &registry).await;
        assert!(failures.is_empty(), "移除不应报失败: {failures:?}");
        assert!(!registry.get("mcp__one__echo").is_some());
        assert!(registry.get("mcp__two__echo").is_some());
        let retired = handle_of(&manager, "one");
        assert!(retired.is_none(), "删掉的 server 不该留在管理器里");
        let err = reconnected
            .ensure_connected()
            .await
            .expect_err("退役的句柄不该重连");
        assert!(err.contains("removed"), "错误应说明是配置里删掉了: {err}");

        // 连不上：只跳过它，其余照常
        let mut broken = echo_server("three", &[]);
        broken.command = "definitely-not-a-command-xyz".into();
        let failures = manager
            .sync(&[echo_server("two", &[]), broken], &registry)
            .await;
        assert_eq!(failures.len(), 1, "连不上的只有 three: {failures:?}");
        assert_eq!(failures[0].0, "three");
        assert!(registry.get("mcp__two__echo").is_some());
        assert!(!registry.get("mcp__three__echo").is_some());
        // 失败原因进了目录：source_get 能报出这个源为什么不可用
        let view = registry
            .source_view(&SourceId::mcp("three"))
            .expect("连不上的 server 要在目录里");
        assert_eq!(view.status, crate::agent::tools::SourceStatus::NeedsConfig);
        assert!(
            view.detail
                .unwrap_or_default()
                .contains("definitely-not-a-command-xyz"),
            "原因要指向起不来的命令"
        );

        // 收尾：全部移除，子进程随之退出
        let failures = manager.sync(&[], &registry).await;
        assert!(failures.is_empty(), "移除全部不应报失败: {failures:?}");
        assert!(!registry.get("mcp__two__echo").is_some());
        assert!(
            registry.source_failures().is_empty(),
            "没有 server 就没有失败清单"
        );
    }
}
