//! 连接与装配：让已连接的 server 集合与配置对齐
//!
//! daemon 启动（此时一个都没连）与配置热重载走同一个入口 sync：配置里删掉的
//! 断开并移出注册表，配置变了的按新配置重连，新加的连接并装进注册表，没变的
//! 连接不动。单个 server 失败只记原因，不打断其余。
//!
//! 每个 server 的工具集合由 capabilities 按握手声明的能力面装配，整组原子地
//! 替换进注册表。怎么跟一个 server 说话在 transport，不在这里。

use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::{Arc, RwLock};

use tokio::sync::{Mutex, mpsc};

use crate::agent::tool_source::ToolSource;
use crate::agent::tools::registry::{ToolOrigin, ToolRegistry};

use super::capabilities::{self, Catalog};
use super::transport::{McpChangeHandler, McpServiceHandle, McpTimeouts};

// ─── 单个服务器的启动配置 ──────────────────────────────────────

/// 单个 MCP server 的启动配置（内核要用的那一份；配置文件形状与合法性校验
/// 在 wem-protocol 的 settings/mcp 与 daemon 的 config/validate）。
/// 只读一次就交给连接：`${VAR}` 这类展开发生在建立连接时
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerConfig {
    pub name: String,
    /// stdio 形态的命令（url 为空时必填）
    pub command: String,
    pub args: Vec<String>,
    /// stdio 形态的子进程环境变量。值支持 ${VAR} 取环境变量，连接时才展开
    pub env: HashMap<String, String>,
    /// HTTP 形态：Streamable HTTP 端点（Some 时忽略 command/args/env）
    pub url: Option<String>,
    /// HTTP 形态的额外请求头（托管型 server 的鉴权头等）；stdio 形态忽略。
    /// 值支持 ${VAR} 取环境变量，同样只在建立连接时展开——明文 token 不必落盘
    pub headers: HashMap<String, String>,
}

// ─── McpRegistry — Manages MCP server connections ───────────────────

/// MCP server 的连接管理：每个 server 一份连接态，按配置对齐，
/// 并把发现到的工具整组装进注册表。
pub struct McpRegistry {
    /// 已连接的 server。只在启动对齐、热重载和清单刷新时读写；
    /// 网络等待一律在锁外
    servers: RwLock<Vec<(McpServerConfig, Arc<McpServiceHandle>)>>,
    changes: mpsc::UnboundedSender<String>,
    change_rx: Mutex<Option<mpsc::UnboundedReceiver<String>>>,
    /// 文件监听与配置界面可能同时触发重载：对齐串行执行，
    /// 后到的按先到的结果重新算方案
    syncing: Mutex<()>,
    /// 每个 server 的连接、发现、调用各自的上界
    timeouts: McpTimeouts,
}

impl Default for McpRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl McpRegistry {
    pub fn new() -> Self {
        let (changes, change_rx) = mpsc::unbounded_channel();
        Self {
            servers: RwLock::new(Vec::new()),
            changes,
            change_rx: Mutex::new(Some(change_rx)),
            syncing: Mutex::new(()),
            timeouts: McpTimeouts::default(),
        }
    }

    /// 订阅 server 的清单变化通知（tools、resources、prompts 三个面同一处），
    /// 并原子刷新全局 ToolRegistry。
    pub fn spawn_refresh(self: Arc<Self>, registry: Arc<ToolRegistry>) {
        tokio::spawn(async move { self.run_refresh(registry).await });
    }

    async fn run_refresh(self: Arc<Self>, registry: Arc<ToolRegistry>) {
        let Some(mut changes) = self.change_rx.lock().await.take() else {
            return;
        };
        while let Some(server) = changes.recv().await {
            if let Err(error) = self.refresh_server(&server, &registry).await {
                tracing::warn!("MCP server '{server}' 清单刷新失败: {error}");
            }
        }
    }

    async fn refresh_server(&self, server: &str, registry: &ToolRegistry) -> Result<(), String> {
        let handle = {
            let servers = self.servers.read().unwrap_or_else(|e| e.into_inner());
            servers
                .iter()
                .find(|(config, _)| config.name == server)
                .map(|(_, handle)| handle.clone())
        }
        .ok_or_else(|| "server is not installed".to_string())?;
        let catalog = capabilities::discover(&handle).await?;
        let (tools, verdicts) = capabilities::build_tools(server, &handle, catalog);
        registry.replace_mcp_tools(server, tools, verdicts)
    }

    /// 让已连接的 server 集合与配置对齐。daemon 启动（此时一个都没连）与
    /// 配置热重载共用这一个入口：
    /// - 配置里删掉的：断开，整组工具移出注册表
    /// - 配置变了的：先按上面断开，再按新配置重连
    /// - 新加的：连接并装进注册表
    /// - 没变的：原样保留，连接不动
    ///
    /// 单个 server 失败不影响其余，返回没对齐成功的 server 与原因。
    /// 每个 server 的等待都有上界（握手与发现各自的常量），所以整体耗时上界是
    /// 「server 数 × 单源上界」，不是无穷
    pub async fn sync(
        &self,
        desired: &[McpServerConfig],
        registry: &ToolRegistry,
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
            registry.set_source_failure(&ToolSource::mcp(server.as_str()), Some(reason.clone()));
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
            registry.set_source_failure(&ToolSource::mcp(config.name.as_str()), reason);
        }
        // 配置里不再有的 server：原因跟着走。它可能从没装成过（不在已连接的
        // 清单里），走不到上面那条移除路径
        for source in registry.source_failures().into_keys() {
            if !desired
                .iter()
                .any(|config| ToolSource::mcp(config.name.as_str()) == source)
            {
                registry.set_source_failure(&source, None);
            }
        }
        failures
    }

    /// 断开并移除一个 server。先退役再断开：旧工具快照里的调用不会把它
    /// 重连回来；最后才把整组工具移出注册表
    async fn remove_server(&self, name: &str, registry: &ToolRegistry) {
        let handle = {
            let mut servers = self.servers.write().unwrap_or_else(|e| e.into_inner());
            let Some(index) = servers.iter().position(|(config, _)| config.name == name) else {
                return;
            };
            servers.remove(index).1
        };
        handle.retire();
        handle.disconnect().await;
        registry.remove_origin(&ToolOrigin::Mcp {
            server: name.to_string(),
        });
        tracing::info!("MCP server '{name}' disconnected and removed");
    }

    /// 按配置新建一个 server：握手、发现清单、整组装进注册表。
    /// 装不进去（例如与别的来源重名）就连忙断开，不留一个连着却用不上的进程
    async fn install_server(
        &self,
        config: &McpServerConfig,
        registry: &ToolRegistry,
    ) -> Result<(), String> {
        let (handle, catalog) =
            Self::connect_server(config, self.changes.clone(), self.timeouts).await?;
        let count = catalog.remote_tool_count();
        let (tools, verdicts) = capabilities::build_tools(&config.name, &handle, catalog);
        if let Err(error) = registry.replace_mcp_tools(&config.name, tools, verdicts) {
            handle.retire();
            handle.disconnect().await;
            return Err(error);
        }
        tracing::info!(
            "MCP server '{}' connected, {count} remote tools discovered",
            config.name
        );
        self.servers
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push((config.clone(), handle));
        Ok(())
    }

    /// 首次连接：握手 + 清单发现（重连路径不走这里——工具签名已固定）。
    /// 发现失败要亲手把刚起的子进程收掉：失败的对齐不该留下一个连着的进程
    async fn connect_server(
        cfg: &McpServerConfig,
        changes: mpsc::UnboundedSender<String>,
        timeouts: McpTimeouts,
    ) -> Result<(Arc<McpServiceHandle>, Catalog), String> {
        let handler = McpChangeHandler::new(&cfg.name, changes.clone());
        let service = McpServiceHandle::connect(cfg, handler, timeouts).await?;
        let handle = Arc::new(McpServiceHandle::new(
            cfg.clone(),
            service,
            changes,
            timeouts,
        ));
        match capabilities::discover(&handle).await {
            Ok(catalog) => Ok((handle, catalog)),
            Err(error) => {
                handle.retire();
                handle.disconnect().await;
                Err(error)
            }
        }
    }
}

// ─── 对齐方案 ──────────────────────────────────────────────────────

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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::time::Duration;

    use crate::agent::tools::ToolContext;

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

    /// 缺变量的 server 连不上，原因写明缺哪个变量；同一个原因在目录里查得到
    #[tokio::test]
    async fn missing_env_variable_fails_the_server_with_its_name() {
        let registry = ToolRegistry::new();
        let manager = McpRegistry::new();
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
            .source_view(&ToolSource::mcp("needs-token"))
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
        let registry = ToolRegistry::new();
        let manager = McpRegistry::new();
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
                .source_view(&ToolSource::mcp("needs-token"))
                .and_then(|view| view.detail),
            Some("env[MCP_TOKEN]: 缺环境变量 WEM_TEST_ABSENT_VAR".to_string())
        );

        // 配置里删掉：目录里不再提它
        manager.sync(&[], &registry).await;
        assert!(
            registry
                .source_view(&ToolSource::mcp("needs-token"))
                .is_none(),
            "配置里没有它了，目录里也不该提"
        );
    }

    // ─── 真实子进程链路 ────────────────────────────────────────────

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
    fn handle_of(manager: &McpRegistry, name: &str) -> Option<Arc<McpServiceHandle>> {
        manager
            .servers
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(config, _)| config.name == name)
            .map(|(_, handle)| handle.clone())
    }

    /// 机器上有没有 node：真实链路的用例都起这个脚本当子进程
    async fn node_available() -> bool {
        let ready = tokio::process::Command::new("node")
            .arg("--version")
            .output()
            .await
            .map(|output| output.status.success())
            .unwrap_or(false);
        if !ready {
            eprintln!("跳过：机器上没有 node，起不了测试用的 MCP server 脚本");
        }
        ready
    }

    /// 测试注入的上界：毫秒量级，用例不必等真实秒数。握手的 1 s 是 node
    /// 冷启动（约 0.1 s）的十倍余量；调用那条路只剩一次应答，给一半就够，
    /// 也顺带让 timeout_text 的毫秒写法被真正读到
    fn fast_timeouts() -> McpTimeouts {
        McpTimeouts {
            connect: Duration::from_secs(1),
            discover: Duration::from_secs(2),
            call: Duration::from_millis(500),
        }
    }

    fn manager_with_timeouts(timeouts: McpTimeouts) -> McpRegistry {
        McpRegistry {
            timeouts,
            ..McpRegistry::new()
        }
    }

    fn ctx() -> ToolContext {
        crate::tests::test_ctx(std::path::Path::new("."))
    }

    /// 接受连接却不应答的 server：对齐在界内返回，它进失败表，其余 server 照常
    /// 装上（它排在前面，失败不打断后面的）
    #[tokio::test]
    async fn a_silent_server_times_out_and_the_others_still_install() {
        if !node_available().await {
            return;
        }
        let registry = ToolRegistry::new();
        let manager = manager_with_timeouts(fast_timeouts());
        let silent = "连接超时（1s）：server 没在界内完成 initialize 握手";

        let started = std::time::Instant::now();
        let failures = manager
            .sync(
                &[
                    echo_server("silent", &["--hang=all"]),
                    echo_server("works", &[]),
                ],
                &registry,
            )
            .await;

        assert!(
            started.elapsed() < Duration::from_secs(5),
            "不应答的 server 只能花掉自己的上界: {:?}",
            started.elapsed()
        );
        assert_eq!(failures, vec![("silent".to_string(), silent.to_string())]);
        assert!(
            registry.get("mcp__works__echo").is_some(),
            "排在后面的 server 照常装上"
        );
        assert_eq!(
            registry
                .source_view(&ToolSource::mcp("silent"))
                .and_then(|view| view.detail),
            Some(silent.to_string()),
            "失败原因要能被 source_get / 设置页读到"
        );
    }

    /// 调用一个不应答的工具：界内返回一条失败结果，不是挂住。握手与清单都正常，
    /// 只有 tools/call 不答——工具已经装进注册表，被调用的那一刻才卡
    #[tokio::test]
    async fn a_call_to_a_silent_tool_fails_instead_of_hanging() {
        if !node_available().await {
            return;
        }
        let registry = ToolRegistry::new();
        let manager = manager_with_timeouts(fast_timeouts());
        let failures = manager
            .sync(
                &[echo_server("silent-call", &["--hang=tools/call"])],
                &registry,
            )
            .await;
        assert!(failures.is_empty(), "握手与清单都正常: {failures:?}");
        let entry = registry
            .get("mcp__silent-call__echo")
            .expect("工具应装进注册表");

        let started = std::time::Instant::now();
        let result = entry
            .tool()
            .execute(serde_json::json!({ "text": "hi" }), &ctx())
            .await;

        assert!(
            started.elapsed() < Duration::from_secs(5),
            "调用只能花掉自己的上界: {:?}",
            started.elapsed()
        );
        assert_eq!(
            result.content,
            "tools/call 超时（500ms）：server 没在界内答复"
        );
        assert!(result.is_error(), "{result:?}");
    }

    /// 真实链路：对齐走完握手、发现、安装、重连、移除。机器上没有 node
    /// 就跑不了这个脚本，跳过并说明
    #[tokio::test]
    async fn sync_follows_the_config_against_a_real_server() {
        if !node_available().await {
            return;
        }
        let registry = ToolRegistry::new();
        let manager = McpRegistry::new();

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
        assert!(registry.get("mcp__one__echo").is_none());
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
            .source_view(&ToolSource::mcp("three"))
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

    /// 命令写的是本机确实有的可执行（node）：照原样起，不走补全；args 里的 -y
    /// 与 @scope/name 这类串原样交给子进程——npm 生态的 server 都这么写，夹具
    /// 把不认识的参数忽略掉，能起来并握手就说明命令行没被搞坏
    #[tokio::test]
    async fn a_command_that_exists_is_spawned_as_written() {
        if !node_available().await {
            return;
        }
        let registry = ToolRegistry::new();
        let manager = McpRegistry::new();
        let failures = manager
            .sync(
                &[echo_server("npm-style", &["-y", "@z_ai/mcp-server"])],
                &registry,
            )
            .await;
        assert!(failures.is_empty(), "{failures:?}");

        let echo = registry
            .get("mcp__npm-style__echo")
            .expect("工具应装进注册表")
            .tool()
            .execute(serde_json::json!({ "text": "还是好的" }), &ctx())
            .await;
        assert_eq!(echo.content, "还是好的");
        assert!(!echo.is_error(), "{echo:?}");
        manager.sync(&[], &registry).await;
    }

    // ─── 能力面 ────────────────────────────────────────────────────

    /// 只声明 tools 的 server 不该多出资源与提示工具：能力面没声明，装了也是
    /// 一个调用必失败的入口，徒增模型的选择成本
    #[tokio::test]
    async fn a_tools_only_server_gets_no_resource_or_prompt_tools() {
        if !node_available().await {
            return;
        }
        let registry = ToolRegistry::new();
        let manager = McpRegistry::new();
        let failures = manager.sync(&[echo_server("plain", &[])], &registry).await;
        assert!(failures.is_empty(), "{failures:?}");

        assert_eq!(
            registry.source_operations(&ToolSource::mcp("plain")),
            vec!["mcp__plain__echo"]
        );
        for name in [
            "mcp__plain__list_resources",
            "mcp__plain__read_resource",
            "mcp__plain__list_prompts",
            "mcp__plain__get_prompt",
        ] {
            assert!(registry.get(name).is_none(), "没声明能力面却装了 {name}");
        }
        manager.sync(&[], &registry).await;
    }

    /// 声明了 resources 与 prompts 的 server：四个导航工具都在，名字对得上。
    /// 顺带验证 tools/list 的两页被翻完（远端工具一个都不少）
    #[tokio::test]
    async fn declared_capabilities_install_the_four_navigation_tools() {
        if !node_available().await {
            return;
        }
        let registry = ToolRegistry::new();
        let manager = McpRegistry::new();
        let failures = manager
            .sync(
                &[echo_server("rich", &["--resources", "--pages=2"])],
                &registry,
            )
            .await;
        assert!(failures.is_empty(), "{failures:?}");

        assert_eq!(
            registry.source_operations(&ToolSource::mcp("rich")),
            vec![
                "mcp__rich__echo-1",
                "mcp__rich__echo-2",
                "mcp__rich__get_prompt",
                "mcp__rich__list_prompts",
                "mcp__rich__list_resources",
                "mcp__rich__read_resource",
            ],
            "两页远端工具 + 四个导航工具"
        );
        // 参数契约：读资源要 uri，取提示要 name 与 arguments
        let read_resource = registry.get("mcp__rich__read_resource").unwrap();
        assert_eq!(
            read_resource.spec.input_schema["required"],
            serde_json::json!(["uri"])
        );
        let get_prompt = registry.get("mcp__rich__get_prompt").unwrap();
        assert_eq!(
            get_prompt.spec.input_schema["required"],
            serde_json::json!(["name"])
        );
        assert!(
            get_prompt.spec.input_schema["properties"]["arguments"].is_object(),
            "{}",
            get_prompt.spec.input_schema
        );
        manager.sync(&[], &registry).await;
    }

    /// resources/list 的两页要拼起来，模板单列一段
    #[tokio::test]
    async fn list_resources_combines_pages_and_lists_templates() {
        if !node_available().await {
            return;
        }
        let registry = ToolRegistry::new();
        let manager = McpRegistry::new();
        manager
            .sync(
                &[echo_server("pages", &["--resources", "--pages=2"])],
                &registry,
            )
            .await;

        let result = registry
            .get("mcp__pages__list_resources")
            .expect("声明了 resources 就该有这个工具")
            .tool()
            .execute(serde_json::json!({}), &ctx())
            .await;

        assert!(!result.is_error(), "{result:?}");
        assert_eq!(
            result.content,
            "Resources (2):\n\
             - wem://doc/1  doc-1  text/plain  第 1 页的文档\n\
             - wem://doc/2  doc-2  text/plain  第 2 页的文档\n\
             Resource templates (1):\n\
             - wem://doc/{id}  doc  text/plain  按 id 取一份文档"
        );
        manager.sync(&[], &registry).await;
    }

    /// 文本资源直出；二进制资源落盘，上下文里只有路径
    #[tokio::test]
    async fn read_resource_returns_text_and_spills_blobs() {
        if !node_available().await {
            return;
        }
        let registry = ToolRegistry::new();
        let manager = McpRegistry::new();
        manager
            .sync(&[echo_server("res", &["--resources"])], &registry)
            .await;
        let tool = registry
            .get("mcp__res__read_resource")
            .expect("声明了 resources 就该有这个工具");
        // 落盘进这个会话自己的目录，用例之间不打架
        let mut ctx = ctx();
        crate::tests::rebind_scope(
            &mut ctx,
            format!("mcp-read-test-{}", uuid::Uuid::new_v4().simple()),
        );

        let text = tool
            .tool()
            .execute(serde_json::json!({ "uri": "wem://doc/1" }), &ctx)
            .await;
        assert_eq!(text.content, "文档内容：wem://doc/1");
        assert!(!text.is_error(), "{text:?}");

        let blob = tool
            .tool()
            .execute(serde_json::json!({ "uri": "wem://blob" }), &ctx)
            .await;
        assert!(!blob.is_error(), "{blob:?}");
        assert_eq!(
            blob.content,
            format!(
                "(binary content saved to {} — 15 bytes, application/octet-stream, uri: wem://blob)",
                blob_path(&ctx).display()
            )
        );
        assert_eq!(
            tokio::fs::read(blob_path(&ctx)).await.unwrap(),
            "二进制载荷".as_bytes()
        );

        let _ = tokio::fs::remove_dir_all(wem_layout::session_dir(&ctx.ident.scope_id)).await;
        manager.sync(&[], &registry).await;
    }

    /// 会话工具目录里唯一的落盘文件（用例把它当「这次 blob 落在哪」）
    fn blob_path(ctx: &ToolContext) -> std::path::PathBuf {
        let dir = wem_layout::session_dir(&ctx.ident.scope_id).join("tools");
        let mut entries = std::fs::read_dir(&dir)
            .unwrap_or_else(|error| panic!("落盘目录 {} 读不到: {error}", dir.display()));
        let path = entries
            .next()
            .expect("blob 应落盘")
            .expect("目录项可读")
            .path();
        assert!(entries.next().is_none(), "只该有一个落盘文件: {path:?}");
        path
    }

    /// 带参数取提示：server 渲染的结果原样回来
    #[tokio::test]
    async fn get_prompt_renders_arguments() {
        if !node_available().await {
            return;
        }
        let registry = ToolRegistry::new();
        let manager = McpRegistry::new();
        manager
            .sync(&[echo_server("pr", &["--resources"])], &registry)
            .await;

        let listed = registry
            .get("mcp__pr__list_prompts")
            .expect("声明了 prompts 就该有这个工具")
            .tool()
            .execute(serde_json::json!({}), &ctx())
            .await;
        assert_eq!(
            listed.content,
            "Prompts (2):\n\
             - review — 审阅一段代码 — arguments: code (required)\n\
             - daily — 没有参数的提示"
        );

        let rendered = registry
            .get("mcp__pr__get_prompt")
            .expect("声明了 prompts 就该有这个工具")
            .tool()
            .execute(
                serde_json::json!({ "name": "review", "arguments": { "code": "fn main() {}" } }),
                &ctx(),
            )
            .await;
        assert_eq!(
            rendered.content,
            "审阅一段代码\n\n[user]\n请审阅：fn main() {}"
        );
        assert!(!rendered.is_error(), "{rendered:?}");
        manager.sync(&[], &registry).await;
    }

    /// server 一直回 nextCursor：翻页到上界就收手，把原因交给模型；
    /// 连接不受影响，同一个 server 的其他工具照常可用
    #[tokio::test]
    async fn an_endless_cursor_stops_at_the_page_cap() {
        if !node_available().await {
            return;
        }
        let registry = ToolRegistry::new();
        let manager = McpRegistry::new();
        let failures = manager
            .sync(
                &[echo_server("endless", &["--resources", "--endless"])],
                &registry,
            )
            .await;
        assert!(failures.is_empty(), "{failures:?}");

        let result = registry
            .get("mcp__endless__list_resources")
            .unwrap()
            .tool()
            .execute(serde_json::json!({}), &ctx())
            .await;
        assert_eq!(
            result.content,
            "resources/list 翻了 100 页还没到底：server 一直在回 nextCursor，翻页到此为止"
        );
        assert!(result.is_error(), "{result:?}");

        let echo = registry
            .get("mcp__endless__echo")
            .unwrap()
            .tool()
            .execute(serde_json::json!({ "text": "还是好的" }), &ctx())
            .await;
        assert_eq!(echo.content, "还是好的");
        manager.sync(&[], &registry).await;
    }

    /// resources 与 prompts 的清单变化通知都触发该 server 的重发现：
    /// server 换了清单并推一条通知，注册表里的工具说明随之更新
    #[tokio::test]
    async fn list_changed_notifications_refresh_the_server_catalog() {
        if !node_available().await {
            return;
        }
        for face in ["resources", "prompts"] {
            let registry = Arc::new(ToolRegistry::new());
            let manager = Arc::new(McpRegistry::new());
            manager.clone().spawn_refresh(registry.clone());
            let server = format!("notify-{face}");
            let notify = format!("--notify={face}");
            let failures = manager
                .sync(
                    &[echo_server(&server, &["--resources", &notify])],
                    &registry,
                )
                .await;
            assert!(failures.is_empty(), "{failures:?}");

            let mut changes = registry.subscribe_changes();
            let before = registry.generation();
            let echo = format!("mcp__{server}__echo");
            let call = registry
                .get(&echo)
                .expect("远端工具应装进注册表")
                .tool()
                .execute(serde_json::json!({ "text": "go" }), &ctx())
                .await;
            assert_eq!(call.content, "go");

            // 刷新是异步的：等注册表的这次改动，不 sleep
            let refreshed = tokio::time::timeout(Duration::from_secs(5), async {
                while registry.generation() <= before {
                    changes.recv().await.expect("注册表变更通道应还活着");
                }
            })
            .await;
            assert!(refreshed.is_ok(), "{face}/list_changed 没触发刷新");
            assert!(
                registry
                    .get(&echo)
                    .expect("刷新后工具还在")
                    .spec
                    .description
                    .contains("清单已刷新"),
                "{face}/list_changed 触发的刷新没读到新清单"
            );
            manager.sync(&[], &registry).await;
        }
    }
}
