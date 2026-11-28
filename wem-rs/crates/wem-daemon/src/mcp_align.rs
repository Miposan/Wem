//! MCP 对齐的后台调度 —— 保存配置与热重载只投递最新期望，不等连接完成
//!
//! 一次对齐要付的是连接握手与工具发现的账（每个 server 各有上界，见 wem-agent
//! 的 tools::mcp）。逐个串行地对齐 N 个挂死的端点就是 N 个上界叠加，等着它的人
//! （设置页保存、文件监听）就分不出「保存成功」和「卡住」。所以对齐挪到后台：
//!
//! - 投递：McpAligner::request 只把最新的期望配置写进一个 watch 通道就返回，
//!   它是同步函数——调用方没有 await 可用，保存不可能等对齐；
//! - 合并：drain 同一时刻只跑一轮对齐。跑的过程中新投递的只覆盖期望值，这一轮
//!   结束后再取最新那份对齐一次，中间的版本直接丢弃；
//! - 失败的可见性不变：原因仍由 McpRegistry::sync 写进工具注册表的来源失败表，
//!   agent.mcp.status 与 source_get 读的就是它。

use std::future::Future;
use std::sync::Arc;

use tokio::sync::watch;
use wem_agent::agent::tools::{McpRegistry, ToolRegistry};
use wem_protocol::settings::McpServerConfig;

/// 待对齐的期望配置：None = 没有待办
type Desired = Option<Vec<McpServerConfig>>;

/// 对齐期望的投递端。daemon 进程里一份，随 DaemonState 活过整个进程
pub(crate) struct McpAligner {
    desired: watch::Sender<Desired>,
}

impl McpAligner {
    /// 起一条后台对齐循环，交出投递端。进程里只该有一条：多一条就多一路并发
    /// 对齐，上面那套合并语义也就没了。调用方须已在 tokio 运行时里（init 是 async）
    pub(crate) fn spawn(mcp: Arc<McpRegistry>, registry: Arc<ToolRegistry>) -> Self {
        let (desired, pending) = watch::channel(None);
        tokio::spawn(drain(pending, move |servers| {
            let mcp = Arc::clone(&mcp);
            let registry = Arc::clone(&registry);
            async move { align_once(&mcp, &servers, &registry).await }
        }));
        Self { desired }
    }

    /// 投递最新的期望配置，立刻返回：对齐要花的连接时间由后台循环付
    pub(crate) fn request(&self, servers: &[McpServerConfig]) {
        self.desired.send_replace(Some(servers.to_vec()));
    }
}

/// 对齐一次：连不上的 server 记 warn 跳过，原因同样在 sync 里进注册表的来源
/// 失败表，不影响其余配置生效。daemon 启动（此刻一个都没连）与后台循环共用这份
pub(crate) async fn align_once(
    mcp: &McpRegistry,
    servers: &[McpServerConfig],
    registry: &ToolRegistry,
) {
    for (server, reason) in mcp.sync(servers, registry).await {
        tracing::warn!("MCP server '{server}' 未连上，跳过: {reason}");
    }
}

/// 合并循环：等到有期望就对齐一轮；这一轮跑的时候来的投递只覆盖期望值，跑完
/// 再看一眼有没有更新的——所以连续多次改动最多对齐两轮（首轮 + 收尾一轮）。
/// 期望配置按值交给对齐方：让它自己持有，省掉一把跨 await 的借用
async fn drain<F, Fut>(mut pending: watch::Receiver<Desired>, align: F)
where
    F: Fn(Vec<McpServerConfig>) -> Fut,
    Fut: Future<Output = ()>,
{
    // 投递端全部 drop（进程收尾）时 changed 返回 Err，循环随之结束
    while pending.changed().await.is_ok() {
        let Some(servers) = pending.borrow_and_update().clone() else {
            continue;
        };
        align(servers).await;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use tokio::sync::{Notify, mpsc};

    use super::*;

    /// 期望配置里只有名字对用例有意义
    fn server(name: &str) -> McpServerConfig {
        McpServerConfig {
            name: name.to_string(),
            command: "run-mcp".to_string(),
            args: Vec::new(),
            env: HashMap::new(),
            url: None,
            headers: HashMap::new(),
        }
    }

    /// 命令不存在的 server：连接必定失败，用来看失败落到哪
    fn missing_command_server(name: &str) -> McpServerConfig {
        McpServerConfig {
            command: "wem-no-such-mcp-command".to_string(),
            ..server(name)
        }
    }

    fn names(servers: &[McpServerConfig]) -> Vec<String> {
        servers.iter().map(|server| server.name.clone()).collect()
    }

    /// 三次连续投递只跑两轮：首轮对齐的是第一份；跑的过程中来的第二、第三份只
    /// 留最后一份，收尾那一轮对齐的是第三份，第二份被丢弃
    #[tokio::test]
    async fn a_burst_of_requests_runs_the_first_and_then_only_the_latest() {
        let (desired, pending) = watch::channel(None);
        let aligner = McpAligner { desired };
        let runs: Arc<Mutex<Vec<Vec<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let gate = Arc::new(Notify::new());
        let (started_tx, mut started_rx) = mpsc::unbounded_channel();
        let (finished_tx, mut finished_rx) = mpsc::unbounded_channel();

        let loop_task = tokio::spawn(drain(pending, {
            let runs = Arc::clone(&runs);
            let gate = Arc::clone(&gate);
            move |servers: Vec<McpServerConfig>| {
                let run = names(&servers);
                let first = {
                    let mut runs = runs.lock().unwrap_or_else(|e| e.into_inner());
                    let first = runs.is_empty();
                    runs.push(run.clone());
                    first
                };
                let gate = Arc::clone(&gate);
                let started_tx = started_tx.clone();
                let finished_tx = finished_tx.clone();
                async move {
                    let _ = started_tx.send(());
                    if first {
                        // 首轮卡住：模拟一次要等连接的对齐
                        gate.notified().await;
                    }
                    let _ = finished_tx.send(run);
                }
            }
        }));

        aligner.request(&[server("first")]);
        started_rx.recv().await.expect("首轮对齐应已开始");
        aligner.request(&[server("middle")]);
        aligner.request(&[server("latest")]);
        gate.notify_one();

        assert_eq!(finished_rx.recv().await, Some(vec!["first".to_string()]));
        assert_eq!(
            finished_rx.recv().await,
            Some(vec!["latest".to_string()]),
            "收尾那一轮对齐的是最新那份，中间那份被丢弃"
        );

        // 待办已清空：丢掉投递端，循环退出，确认没有第三轮
        drop(aligner);
        let _ = loop_task.await;
        assert_eq!(
            *runs.lock().unwrap_or_else(|e| e.into_inner()),
            vec![vec!["first".to_string()], vec!["latest".to_string()]]
        );
    }

    /// 对齐卡在连接里的时候投递已经返回：保存配置这条路径不会停在等对齐上
    #[tokio::test]
    async fn a_request_returns_while_an_alignment_is_still_running() {
        let (desired, pending) = watch::channel(None);
        let aligner = McpAligner { desired };
        let gate = Arc::new(Notify::new());
        let (started_tx, mut started_rx) = mpsc::unbounded_channel();
        let (finished_tx, mut finished_rx) = mpsc::unbounded_channel();

        let loop_task = tokio::spawn(drain(pending, {
            let gate = Arc::clone(&gate);
            move |servers: Vec<McpServerConfig>| {
                let run = names(&servers);
                let gate = Arc::clone(&gate);
                let started_tx = started_tx.clone();
                let finished_tx = finished_tx.clone();
                async move {
                    let _ = started_tx.send(());
                    gate.notified().await;
                    let _ = finished_tx.send(run);
                }
            }
        }));

        aligner.request(&[server("hung")]);
        started_rx.recv().await.expect("对齐应已开始");
        // 上一轮还卡在 gate 上，这两行照样执行到了：投递不等待对齐
        aligner.request(&[server("next")]);
        assert!(
            finished_rx.try_recv().is_err(),
            "对齐没结束，投递就已经返回了"
        );

        gate.notify_one();
        assert_eq!(finished_rx.recv().await, Some(vec!["hung".to_string()]));
        gate.notify_one();
        assert_eq!(finished_rx.recv().await, Some(vec!["next".to_string()]));
        drop(aligner);
        let _ = loop_task.await;
    }

    /// 对齐失败不回到调用方（投递的返回类型里没有它），并且照旧进注册表的来源
    /// 失败表——agent.mcp.status 与 source_get 读的就是这份；失败之后照样能再投
    #[tokio::test]
    async fn a_failed_alignment_lands_in_the_failure_table_and_not_in_the_caller() {
        let (desired, pending) = watch::channel(None);
        let aligner = McpAligner { desired };
        let mcp = Arc::new(McpRegistry::new());
        let registry = Arc::new(ToolRegistry::new());
        let (done_tx, mut done_rx) = mpsc::unbounded_channel();

        let loop_task = tokio::spawn(drain(pending, {
            let mcp = Arc::clone(&mcp);
            let registry = Arc::clone(&registry);
            move |servers: Vec<McpServerConfig>| {
                let mcp = Arc::clone(&mcp);
                let registry = Arc::clone(&registry);
                let done_tx = done_tx.clone();
                async move {
                    align_once(&mcp, &servers, &registry).await;
                    let _ = done_tx.send(());
                }
            }
        }));

        let ghost = missing_command_server("ghost");
        aligner.request(std::slice::from_ref(&ghost));
        done_rx.recv().await.expect("这一轮对齐应已结束");

        let failures: Vec<(String, String)> = registry
            .source_failures()
            .into_iter()
            .map(|(source, reason)| (source.local_name().to_string(), reason))
            .collect();
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert_eq!(
            failures.first().map(|(name, _)| name.as_str()),
            Some("ghost")
        );
        assert!(
            failures
                .first()
                .is_some_and(|(_, reason)| reason.contains("wem-no-such-mcp-command")),
            "原因要说出是哪个命令起不来: {failures:?}"
        );

        // 失败之后循环照旧在：再投一次还会对齐（还连不上就再记一次原因）
        aligner.request(std::slice::from_ref(&ghost));
        done_rx.recv().await.expect("第二轮对齐应已结束");
        drop(aligner);
        let _ = loop_task.await;
    }
}
