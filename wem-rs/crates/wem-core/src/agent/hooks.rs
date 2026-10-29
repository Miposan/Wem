//! 生命周期 Hooks —— 对标 Claude Code 的 registeredHooks
//!
//! 协议：
//! - stdin 喂完整 payload：{"event", "session_id", "cwd", "tool", "tool_input", "tool_result"?}
//! - 退出码三级：0 = 放行；1 = 给用户看的错误（显示不阻断）；2 = 给模型的阻塞错误
//! - stdout 以 `{` 开头时尝试 JSON 决策：
//!   {"decision": "block"|"approve"|"ask", "reason", "updatedInput"?, "additionalContext"?}
//!   - block → 同 exit 2（收窄）
//!   - ask → 强制询问（收窄：hook 只能收紧，approve 记录但忽略——不变量）
//!   - additionalContext → 作为附加内容回灌模型
//! - 单 hook 超时（默认 10s，超时按 exit 1 处理并记录）——脚本挂死不拖死工具批次
//! - matcher：globset 工具名过滤，spawn 之前完成

use std::collections::HashMap;

pub use wem_protocol::hooks::{HookConfig, HookEvent};

/// 单个 hook 的超时（脚本挂死的防线）
const HOOK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Hook 执行结果
#[derive(Debug, Clone)]
pub struct HookOutcome {
    /// 判定：放行 / 阻止（带原因）/ 强制询问（收窄）
    pub decision: HookDecision,
    /// hook 的 stdout（非空时携带，多个 hook 的输出拼接）。
    /// PostToolUse 把它作为附加内容回灌模型——「改完自动检查」的通道
    pub output: Option<String>,
    /// JSON 决策的 additionalContext（附加进模型上下文）
    pub additional_context: Option<String>,
}

impl HookOutcome {
    /// 放行（无输出）
    pub fn pass() -> Self {
        Self {
            decision: HookDecision::Pass,
            output: None,
            additional_context: None,
        }
    }
}

/// Hook 判定
#[derive(Debug, Clone)]
pub enum HookDecision {
    /// 放行
    Pass,
    /// 阻止（带原因，回灌模型/用户）
    Block(String),
    /// 强制询问（hook 只能收紧——把这次调用交给审批）
    Ask(String),
}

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

    pub fn empty() -> Self {
        Self {
            by_event: HashMap::new(),
        }
    }

    /// 该事件是否配置了 hook（Stop 等路径避免无谓构造 payload）
    pub fn has_hooks_for(&self, event: HookEvent) -> bool {
        self.by_event.get(&event).is_some_and(|v| !v.is_empty())
    }

    /// 运行某事件的所有 hook：任一 Block → Block（最先者胜）；否则 Pass。
    /// 输出（stdout）与 additionalContext 聚合携带。
    /// tool_name 用于 PreToolUse/PostToolUse 的 matcher 过滤。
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
            if let (Some(m), Some(tn)) = (&h.matcher, tool_name)
                && !glob_match(m, tn)
            {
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
                    // hook 执行失败（含超时）不阻断主流程，留痕
                    tracing::warn!(command = %h.command, error = %e, "hook 执行失败");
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
/// 超时按 exit 1（给用户看的错误）处理
async fn run_hook(command: &str, payload: &serde_json::Value) -> std::io::Result<HookOutcome> {
    use tokio::io::AsyncWriteExt;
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
        .kill_on_drop(true)
        .spawn()?;

    if let Some(stdin) = child.stdin.as_mut() {
        let _ = stdin.write_all(json.as_bytes()).await;
    }
    let output = match tokio::time::timeout(HOOK_TIMEOUT, child.wait_with_output()).await {
        Ok(out) => out?,
        Err(_) => {
            // 超时：wait future 丢弃 → child 丢弃 → kill_on_drop 杀掉；按非阻断处理
            tracing::warn!(%command, "hook 超时（10s），按非阻断错误处理");
            return Ok(HookOutcome::pass());
        }
    };

    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok(classify_output(&stdout, output.status.code()))
}

/// 退出码三级 + stdout JSON 决策的纯解析（shell 无关，便于单测直喂字符串）。
/// 语义见模块头注释
fn classify_output(stdout: &str, code: Option<i32>) -> HookOutcome {
    match code {
        Some(2) => HookOutcome {
            decision: HookDecision::Block(if stdout.is_empty() {
                "blocked by hook".into()
            } else {
                stdout.to_string()
            }),
            output: None,
            additional_context: None,
        },
        Some(1) => {
            // 给用户看的错误：显示（日志）但不阻断
            tracing::warn!(detail = %stdout, "hook 报告错误（非阻断）");
            HookOutcome::pass()
        }
        _ => {
            // 0 或其他：stdout 以 { 开头尝试 JSON 决策
            let mut outcome = HookOutcome {
                decision: HookDecision::Pass,
                output: (!stdout.is_empty() && !stdout.starts_with('{'))
                    .then(|| stdout.to_string()),
                additional_context: None,
            };
            if stdout.starts_with('{')
                && let Ok(v) = serde_json::from_str::<serde_json::Value>(stdout)
            {
                let reason = v
                    .get("reason")
                    .and_then(|r| r.as_str())
                    .unwrap_or("hook 决定")
                    .to_string();
                match v.get("decision").and_then(|d| d.as_str()) {
                    Some("block") => {
                        outcome.decision = HookDecision::Block(reason);
                    }
                    Some("ask") => {
                        outcome.decision = HookDecision::Ask(reason);
                    }
                    Some("approve") => {
                        // hook 只能收紧：approve 记录但忽略（不变量）
                        tracing::warn!("hook 请求 approve——忽略（自检只能收紧）");
                    }
                    _ => {}
                }
                if let Some(ctx) = v.get("additionalContext").and_then(|c| c.as_str())
                    && !ctx.is_empty()
                {
                    outcome.additional_context = Some(ctx.to_string());
                }
            }
            outcome
        }
    }
}

/// glob 匹配（matcher 用，如 "file_*" 匹配 "file_read"）
fn glob_match(pattern: &str, s: &str) -> bool {
    globset::Glob::new(pattern)
        .ok()
        .map(|g| g.compile_matcher().is_match(s))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 退出码三级 + stdout JSON 决策（shell 无关的纯解析全覆盖）
    #[test]
    fn hook_protocol_levels() {
        // exit 2 → Block（stdout 为原因）
        let out = classify_output("boom", Some(2));
        match out.decision {
            HookDecision::Block(r) => assert_eq!(r, "boom"),
            other => panic!("应 Block: {other:?}"),
        }
        // exit 1 → 放行（显示不阻断）
        assert!(matches!(
            classify_output("warn", Some(1)).decision,
            HookDecision::Pass
        ));

        // exit 0 + stdout JSON decision=block
        let out = classify_output(r#"{"decision":"block","reason":"no"}"#, Some(0));
        match out.decision {
            HookDecision::Block(r) => assert_eq!(r, "no"),
            other => panic!("应 Block: {other:?}"),
        }

        // decision=ask（收窄：转强制询问）
        let out = classify_output(r#"{"decision":"ask","reason":"check"}"#, Some(0));
        assert!(matches!(out.decision, HookDecision::Ask(_)));

        // decision=approve 忽略（自检只能收紧）
        let out = classify_output(r#"{"decision":"approve"}"#, Some(0));
        assert!(matches!(out.decision, HookDecision::Pass));

        // additionalContext 解析
        let out = classify_output(r#"{"additionalContext":"ctx-here"}"#, Some(0));
        assert_eq!(out.additional_context.as_deref(), Some("ctx-here"));

        // 普通 stdout（非 JSON）→ output 携带（回灌通道）
        let out = classify_output("plain-text", Some(0));
        assert_eq!(out.output.as_deref(), Some("plain-text"));
    }

    /// 真实进程执行：超时防线（脚本 sleep 超过 HOOK_TIMEOUT 时按放行返回）
    #[tokio::test]
    async fn hook_timeout_is_nonblocking() {
        let cmd = if cfg!(target_os = "windows") {
            "powershell -Command Start-Sleep -Seconds 30"
        } else {
            "sleep 30"
        };
        let started = std::time::Instant::now();
        let out = run_hook(cmd, &serde_json::json!({})).await.unwrap();
        assert!(matches!(out.decision, HookDecision::Pass), "超时按放行");
        // 不应真的等满 30s（10s 超时 + 宽限）
        assert!(
            started.elapsed() < std::time::Duration::from_secs(20),
            "超时应生效"
        );
    }
}
