//! 生命周期 Hooks —— 对标 Claude Code 的 registeredHooks
//!
//! 在工具执行前/后执行用户配置的命令，支持阻止 / 透传。
//! 命令经 stdin 收 JSON payload，exit code 2 = Block，其余 = Pass。
//! `HookEvent` / `HookConfig` 类型已下沉到 `wem-protocol`（配置契约），这里 re-export。

use std::collections::HashMap;

pub use wem_protocol::hooks::{HookConfig, HookEvent};

/// Hook 执行结果
#[derive(Debug, Clone)]
pub enum HookOutcome {
    /// 放行
    Pass,
    /// 阻止（带原因，回灌模型/用户）
    Block(String),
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
        Self { by_event: HashMap::new() }
    }

    /// 运行某事件的所有 hook：任一 Block → Block；否则 Pass。
    /// tool_name 用于 PreToolUse/PostToolUse 的 matcher 过滤。
    pub async fn run(
        &self,
        event: HookEvent,
        tool_name: Option<&str>,
        payload: &serde_json::Value,
    ) -> HookOutcome {
        let Some(hooks) = self.by_event.get(&event) else {
            return HookOutcome::Pass;
        };
        for h in hooks {
            if let (Some(m), Some(tn)) = (&h.matcher, tool_name) {
                if !glob_match(m, tn) {
                    continue;
                }
            }
            match run_hook(&h.command, payload).await {
                Ok(HookOutcome::Block(msg)) => return HookOutcome::Block(msg),
                Ok(HookOutcome::Pass) | Err(_) => {} // 放行 / hook 执行失败都不阻断主流程
            }
        }
        HookOutcome::Pass
    }
}

/// 执行单个 hook 命令：stdin 喂 JSON payload，exit code 2 = Block，其余 = Pass。
async fn run_hook(command: &str, payload: &serde_json::Value) -> std::io::Result<HookOutcome> {
    use tokio::io::AsyncWriteExt;
    let json = serde_json::to_string(payload).unwrap_or_default();

    let mut child = if cfg!(target_os = "windows") {
        tokio::process::Command::new("cmd")
            .args(["/C", command])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()?
    } else {
        tokio::process::Command::new("sh")
            .arg("-c")
            .arg(command)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()?
    };

    if let Some(stdin) = child.stdin.as_mut() {
        let _ = stdin.write_all(json.as_bytes()).await;
    }
    let output = child.wait_with_output().await?;

    Ok(match output.status.code() {
        Some(2) => HookOutcome::Block(String::from_utf8_lossy(&output.stdout).to_string()),
        _ => HookOutcome::Pass,
    })
}

/// glob 匹配（matcher 用，如 "file_*" 匹配 "file_read"）
fn glob_match(pattern: &str, s: &str) -> bool {
    globset::Glob::new(pattern)
        .ok()
        .map(|g| g.compile_matcher().is_match(s))
        .unwrap_or(false)
}
