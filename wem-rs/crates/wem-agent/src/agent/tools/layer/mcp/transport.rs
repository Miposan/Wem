//! MCP 的连接层：握手、重连、一次请求，以及几类等待的上界
//!
//! 这一层只回答「怎么跟一个 server 说话」：连上、断了重连、发一个请求、等多久。
//! 请求内容（工具清单、资源、提示）由上层决定，这里不认识它们。

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rmcp::model::{ClientInfo, ServerCapabilities};
use rmcp::service::{NotificationContext, RoleClient, ServiceError};
use rmcp::{ClientHandler, ServiceExt};
use tokio::sync::{Mutex, mpsc};
use wem_protocol::config::McpServerConfig;

// ─── 三类等待的上界 ────────────────────────────────────────────────

/// 连接 + initialize 握手的上界（stdio 起子进程与 HTTP 初始化共用）。
///
/// 防的是对端不答把「对齐」拖死：sync 被 daemon 的配置热重载和设置页保存
/// 等着，没有上界时一个挂住的端点会让保存按钮一直转。
///
/// 取 30 s 的依据是这条路径真正要付的账：PATH 查找、运行时冷启动（node 约
/// 0.1 s）、npx 首次把包拉进缓存，再一个 initialize 往返。codex 的
/// DEFAULT_STARTUP_TIMEOUT（codex-mcp/src/rmcp_client.rs）与 Claude Code 的
/// MCP_TIMEOUT 默认值（services/mcp/client.ts 的 getConnectionTimeoutMs）都在
/// 30 s 这一档。比它小会把「第一次装包」判成配错；比它大则是让一个挂死的
/// 端点白占用户半分钟以上。超时只影响这一次对齐：记一条失败原因，下次对齐
/// 再试一次（没装成的 server 不进已连接清单，本就会被重新尝试），不自动重连
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// 一次清单读取（tools/list、resources/list、resources/templates/list、
/// prompts/list）的上界，翻页算在同一条线里。发现只是读清单，连接已经建好，
/// 正常是毫秒级；有些 server 现算清单（探设备、查库）会慢，给一分钟。与
/// Claude Code 的单请求上限（services/mcp/client.ts 的
/// MCP_REQUEST_TIMEOUT_MS = 60 s）同档。不设：list_changed 触发的刷新与每次
/// 对齐都可能停在一个不回话的 server 上
const DISCOVER_TIMEOUT: Duration = Duration::from_secs(60);

/// 一次实活的上界（tools/call、resources/read、prompts/get）。调用是远端
/// 真正干活，几分钟是合理量级（codex 的 DEFAULT_TOOL_TIMEOUT 取 300 s），
/// 与「读清单」不该是同一条线。不设：server 卡住时那一轮对话永远等下去，
/// 用户既看不到失败原因也没法重试
const CALL_TIMEOUT: Duration = Duration::from_secs(300);

/// 三类等待的上界。daemon 用默认值；测试注入更小的值，
/// 用例不必等真实秒数
#[derive(Clone, Copy, Debug)]
pub(super) struct McpTimeouts {
    pub(super) connect: Duration,
    pub(super) discover: Duration,
    pub(super) call: Duration,
}

impl Default for McpTimeouts {
    fn default() -> Self {
        Self {
            connect: CONNECT_TIMEOUT,
            discover: DISCOVER_TIMEOUT,
            call: CALL_TIMEOUT,
        }
    }
}

/// 失败原因里的上界写法：整秒写「30s」，毫秒级（测试注入的）写「500ms」
fn timeout_text(timeout: Duration) -> String {
    if timeout.subsec_nanos() == 0 && timeout.as_secs() > 0 {
        format!("{}s", timeout.as_secs())
    } else {
        format!("{}ms", timeout.as_millis())
    }
}

/// 一次操作的上界。上界由调用方给：读清单与真正干活不是一个量级（见上面的
/// 两个常量）；超时只结束这一次操作，连接留着，下次照常可用
pub(super) async fn within<T>(
    timeout: Duration,
    method: &str,
    operation: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    match tokio::time::timeout(timeout, operation).await {
        Ok(outcome) => outcome,
        Err(_) => Err(format!(
            "{method} 超时（{}）：server 没在界内答复",
            timeout_text(timeout)
        )),
    }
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

// ─── 单个 server 的连接态 ──────────────────────────────────────────

/// 单个 server 的连接态：config 自持（断线后按需重连），None = 未连接
pub(super) type RunningMcp = rmcp::service::RunningService<rmcp::RoleClient, McpChangeHandler>;

/// 三个清单变化通知（tools、resources、prompts）都发到这个通道，
/// 由 McpManager 按 server 整组重发现
#[derive(Clone)]
pub(super) struct McpChangeHandler {
    server_name: String,
    changes: mpsc::UnboundedSender<String>,
}

impl McpChangeHandler {
    pub(super) fn new(server_name: &str, changes: mpsc::UnboundedSender<String>) -> Self {
        Self {
            server_name: server_name.to_string(),
            changes,
        }
    }

    /// 三个清单通知走同一条路。分不出是哪个面变的不影响结果：重发现一次就把
    /// tools、resources、prompts 三面都读全，装配规则本身也在同一次里重算
    fn notify(&self) {
        let _ = self.changes.send(self.server_name.clone());
    }
}

impl ClientHandler for McpChangeHandler {
    fn on_tool_list_changed(
        &self,
        _context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + Send + '_ {
        self.notify();
        std::future::ready(())
    }

    fn on_resource_list_changed(
        &self,
        _context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + Send + '_ {
        self.notify();
        std::future::ready(())
    }

    fn on_prompt_list_changed(
        &self,
        _context: NotificationContext<RoleClient>,
    ) -> impl Future<Output = ()> + Send + '_ {
        self.notify();
        std::future::ready(())
    }

    fn get_info(&self) -> ClientInfo {
        ClientInfo::default()
    }
}

pub(super) struct McpServiceHandle {
    config: McpServerConfig,
    inner: Mutex<Option<Arc<RunningMcp>>>,
    changes: mpsc::UnboundedSender<String>,
    /// 这个 server 的重连、发现、调用各用多长的上界
    timeouts: McpTimeouts,
    /// 配置里已删掉这个 server。旧工具快照里的调用可能还会找到这里，
    /// 退役后不再重连——否则一次迟到的调用能把刚卸掉的子进程重新拉起来
    retired: AtomicBool,
}

impl McpServiceHandle {
    pub(super) fn new(
        config: McpServerConfig,
        service: RunningMcp,
        changes: mpsc::UnboundedSender<String>,
        timeouts: McpTimeouts,
    ) -> Self {
        Self {
            config,
            inner: Mutex::new(Some(Arc::new(service))),
            changes,
            timeouts,
            retired: AtomicBool::new(false),
        }
    }

    pub(super) fn timeouts(&self) -> McpTimeouts {
        self.timeouts
    }

    /// 建立连接（重连与首次连接共用）。两种形态（url 优先）：
    /// HTTP（Streamable HTTP 端点）或 stdio（spawn 子进程）。
    /// env / headers 的值在这里才展开 ${VAR}——配置里保持占位符原文
    ///
    /// 握手套 connect 上界。超时后传输随超时的 future 一起被丢弃：stdio 的
    /// 子进程由 rmcp 的 ChildWithCleanup 杀掉（child_process.rs 的 Drop），
    /// HTTP 那次 POST 被取消，服务端的会话按它自己的 TTL 过期
    pub(super) async fn connect(
        cfg: &McpServerConfig,
        handler: McpChangeHandler,
        timeouts: McpTimeouts,
    ) -> Result<RunningMcp, String> {
        let timed_out = || {
            format!(
                "连接超时（{}）：server 没在界内完成 initialize 握手",
                timeout_text(timeouts.connect)
            )
        };
        if let Some(url) = &cfg.url {
            let transport = rmcp::transport::StreamableHttpClientTransport::with_client(
                http_client(&cfg.headers)?,
                rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig::with_uri(
                    url.clone(),
                ),
            );
            return match tokio::time::timeout(timeouts.connect, handler.serve(transport)).await {
                Ok(result) => result.map_err(|e| {
                    format!(
                        "initialize MCP connection to '{}' ({url}) failed: {}",
                        cfg.name, e
                    )
                }),
                Err(_) => Err(timed_out()),
            };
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
        match tokio::time::timeout(timeouts.connect, handler.serve(transport)).await {
            Ok(result) => result
                .map_err(|e| format!("initialize MCP connection to '{}' failed: {}", cfg.name, e)),
            Err(_) => Err(timed_out()),
        }
    }

    /// 确保连接可用：未连接则重连（重连期间持锁，并发调用自然串行等待）
    pub(super) async fn ensure_connected(&self) -> Result<(), String> {
        let mut guard = self.inner.lock().await;
        if guard.is_some() {
            return Ok(());
        }
        if self.retired.load(Ordering::Acquire) {
            return Err("MCP server was removed from config".to_string());
        }
        tracing::info!("MCP server '{}' 重连中…", self.config.name);
        let handler = McpChangeHandler::new(&self.config.name, self.changes.clone());
        let service = Self::connect(&self.config, handler, self.timeouts).await?;
        *guard = Some(Arc::new(service));
        tracing::info!("MCP server '{}' 重连成功", self.config.name);
        Ok(())
    }

    /// 当前连接（断开就先连上）。锁内取引用、锁外不持有
    async fn connection(&self) -> Result<Arc<RunningMcp>, String> {
        self.ensure_connected().await?;
        self.inner
            .lock()
            .await
            .clone()
            .ok_or_else(|| "service not connected".to_string())
    }

    /// 一次请求。只有连接本身断了（传输层关闭、发不出去）才重连重试一次——
    /// 对端回的协议错误说明连接还在，重连只是把同一个错误再问一遍。
    /// 上界在调用方（within）：总等待由那条线统一管，重试最多把界内剩下的
    /// 时间用掉
    pub(super) async fn request<T, F, Fut>(&self, method: &str, operation: F) -> Result<T, String>
    where
        F: Fn(Arc<RunningMcp>) -> Fut,
        Fut: Future<Output = Result<T, ServiceError>>,
    {
        let service = self.connection().await?;
        match operation(service).await {
            Ok(value) => Ok(value),
            Err(error) if connection_lost(&error) => {
                tracing::warn!("MCP {method} 失败（{error}），重连一次…");
                {
                    let mut guard = self.inner.lock().await;
                    *guard = None;
                }
                self.ensure_connected().await?;
                let service = self.connection().await?;
                operation(service)
                    .await
                    .map_err(|error| format!("{method} 失败（重连后仍失败）：{error}"))
            }
            Err(error) => Err(format!("{method} 失败：{error}")),
        }
    }

    /// 当前连接上 server 自报的能力面。重连后重新读，能力面变化由此跟着走
    pub(super) async fn peer_capabilities(&self) -> Result<ServerCapabilities, String> {
        let service = self.connection().await?;
        service
            .peer_info()
            .map(|info| info.capabilities.clone())
            .ok_or_else(|| "连接已建立，但握手结果里没有能力声明".to_string())
    }

    pub(super) fn retire(&self) {
        self.retired.store(true, Ordering::Release);
    }

    /// 断开连接。显式取消要拿到所有权；有调用正握着连接时只放手，
    /// 最后一个持有者放下后传输关闭，子进程读到 EOF 退出
    pub(super) async fn disconnect(&self) {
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

/// 重连重试的判据：只有传输层断了才值得再来一次
fn connection_lost(error: &ServiceError) -> bool {
    matches!(
        error,
        ServiceError::TransportClosed | ServiceError::TransportSend(_)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// 上界到了是一条失败原因，不是一直等；毫秒级上界写成 ms（测试注入的值
    /// 都是毫秒级，用例读到的原因要能对上）
    #[tokio::test]
    async fn within_reports_the_method_and_the_bound() {
        let hung = std::future::pending::<Result<(), String>>();
        assert_eq!(
            within(Duration::from_millis(20), "tools/call", hung).await,
            Err("tools/call 超时（20ms）：server 没在界内答复".to_string())
        );
        assert_eq!(
            within(Duration::from_secs(5), "tools/list", async {
                Err::<(), String>("对端拒绝".to_string())
            })
            .await,
            Err("对端拒绝".to_string())
        );
    }
}
