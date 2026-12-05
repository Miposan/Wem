//! Hook 引擎与执行 — 按事件分组、起进程、喂 stdin、读退出码与 stdout、超时收尾

use std::collections::HashMap;

use super::config::HookConfig;
use super::decision::{HookDecision, HookOutcome, classify_output, failure_outcome};
use super::event::HookEvent;

/// 单个 hook 的超时（脚本挂死的防线）
const HOOK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Hook 引擎（按事件分组）
#[derive(Clone)]
pub struct HookEngine {
    by_event: HashMap<HookEvent, Vec<HookConfig>>,
}

impl HookEngine {
    pub fn new(configs: Vec<HookConfig>) -> Self {
        let mut by_event: HashMap<HookEvent, Vec<HookConfig>> = HashMap::new();
        for c in configs {
            by_event.entry(c.event).or_default().push(c);
        }
        Self { by_event }
    }

    /// 该事件是否配置了 hook（Stop 等路径避免无谓构造 payload）
    pub fn has_hooks_for(&self, event: HookEvent) -> bool {
        self.by_event.get(&event).is_some_and(|v| !v.is_empty())
    }

    /// 运行某事件的所有 hook：任一 Block → Block（最先者胜）；否则 Pass。
    /// 输出（stdout）与 additionalContext 聚合携带。
    /// tool_name 用于 PreToolUse/PostToolUse 的 matcher 过滤。
    /// 单个 hook 执行失败（含超时）时，把关事件直接 Block、旁听事件只留痕——
    /// 见 decision::failure_outcome
    pub async fn run(
        &self,
        event: HookEvent,
        tool_name: Option<&str>,
        payload: &serde_json::Value,
    ) -> HookOutcome {
        let Some(hooks) = self.by_event.get(&event) else {
            return HookOutcome::pass();
        };
        let mut outputs: Vec<String> = Vec::new();
        let mut contexts: Vec<String> = Vec::new();
        let mut ask: Option<String> = None;
        for h in hooks {
            if !h.matches(tool_name) {
                continue;
            }
            match run_hook(&h.command, payload).await {
                Ok(outcome) => {
                    match outcome.decision {
                        HookDecision::Block(msg) => {
                            return HookOutcome {
                                decision: HookDecision::Block(msg),
                                output: None,
                                additional_context: None,
                            };
                        }
                        HookDecision::Ask(msg) => ask = Some(msg),
                        HookDecision::Pass => {}
                    }
                    if let Some(o) = outcome.output {
                        outputs.push(o);
                    }
                    if let Some(c) = outcome.additional_context {
                        contexts.push(c);
                    }
                }
                Err(e) => {
                    tracing::warn!(command = %h.command, error = %e, "hook 执行失败");
                    // 把关事件到此为止：检查没跑成，这次调用就不能算通过
                    if event.gates_execution() {
                        return failure_outcome(event, format!("{e}"));
                    }
                }
            }
        }
        HookOutcome {
            decision: ask.map(HookDecision::Ask).unwrap_or(HookDecision::Pass),
            output: (!outputs.is_empty()).then(|| outputs.join("\n")),
            additional_context: (!contexts.is_empty()).then(|| contexts.join("\n")),
        }
    }
}

/// 执行单个 hook 命令：stdin 喂 JSON payload；退出码三级 + stdout JSON 决策。
/// 超时与 spawn 失败一样按执行失败返回 Err——该放行还是该拒绝由事件的把关性
/// 决定（failure_outcome），执行器不替调用方做主
async fn run_hook(command: &str, payload: &serde_json::Value) -> std::io::Result<HookOutcome> {
    run_hook_with_timeout(command, payload, HOOK_TIMEOUT).await
}

/// run_hook 的实现。超时单独传参，是为了让测试用毫秒级超时走同一条路径——
/// 否则验证一次超时要真等满 HOOK_TIMEOUT
async fn run_hook_with_timeout(
    command: &str,
    payload: &serde_json::Value,
    timeout: std::time::Duration,
) -> std::io::Result<HookOutcome> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let json = serde_json::to_string(payload).unwrap_or_default();

    let mut cmd = if cfg!(target_os = "windows") {
        let mut c = tokio::process::Command::new("cmd");
        c.args(["/C", command]);
        c
    } else {
        let mut c = tokio::process::Command::new("sh");
        c.arg("-c").arg(command);
        c
    };
    // kill_on_drop：超时丢弃 wait future 时子进程随之被杀（脚本挂死不留孤儿）
    let mut child = cmd
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;

    // stdin 写完就关：hook 读到 EOF 才开始干活
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(json.as_bytes()).await;
        drop(stdin);
    }

    // 先挂上读取任务再 wait：顺序反过来，输出超过管道缓冲就是两边互等
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let reader = tokio::spawn(async move {
        let mut out = Vec::new();
        if let Some(stream) = stdout.as_mut() {
            let _ = stream.read_to_end(&mut out).await;
        }
        // stderr 不进判定，但必须读掉，否则写满同样卡住子进程
        if let Some(stream) = stderr.as_mut() {
            let _ = stream.read_to_end(&mut Vec::new()).await;
        }
        out
    });

    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(status) => {
            let status = status?;
            let stdout = String::from_utf8_lossy(&reader.await.unwrap_or_default())
                .trim()
                .to_string();
            Ok(classify_output(&stdout, status.code()))
        }
        Err(_) => {
            // 超时：杀整棵树。
            // 只杀 cmd 的话，powershell 这类孙进程仍然活着并占着管道写端，读管道的任务要等它自己退出。
            // 「10 秒超时实际等满 30 秒」就是这么来的
            tracing::warn!(%command, "hook 超时（按执行失败处理）");
            kill_process_tree(&mut child);
            // 收尾有上限：杀树之后应当立刻 EOF，万一没有也不拖住运行时
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), reader).await;
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("hook 超时（上限 {}ms）", timeout.as_millis()),
            ))
        }
    }
}

/// 杀整棵进程树（超时路径专用）：Windows 上 cmd 拉起的孙子进程不受
/// kill_on_drop 管，必须 taskkill /T
fn kill_process_tree(child: &mut tokio::process::Child) {
    #[cfg(target_os = "windows")]
    if let Some(pid) = child.id() {
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .status();
    }
    let _ = child.start_kill();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 真实进程执行：超时防线。超时值用毫秒注入，走的是同一条代码路径——
    /// 真等 10 秒验证一次的用例，跑一次就没人愿意再跑
    #[tokio::test]
    async fn hook_timeout_is_a_failure() {
        let cmd = if cfg!(target_os = "windows") {
            "powershell -Command Start-Sleep -Seconds 30"
        } else {
            "sleep 30"
        };
        let started = std::time::Instant::now();
        let result = run_hook_with_timeout(
            cmd,
            &serde_json::json!({}),
            std::time::Duration::from_millis(300),
        )
        .await;
        // 超时是执行失败，放行还是拒绝由事件的把关性决定（run 里那一步）
        assert!(result.is_err(), "超时应返回执行失败");
        // 卡在「孙进程占着管道」的话这里会等满 30 秒：杀整棵树之后应立即收尾。
        // 上界取 15 秒而非 5 秒——机器满载时 powershell 起停本身就要几秒；
        // 这条要证明的是「没等满那个 30 秒」，不是「几秒内」
        assert!(
            started.elapsed() < std::time::Duration::from_secs(15),
            "超时应立即生效，且不能留下占着管道的子进程"
        );
    }
}
