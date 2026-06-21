//! 生命周期 Hooks —— 对标 Claude Code 的 registeredHooks
//!
//! 在 agent 生命周期点（工具调用前/后、停止、用户提交）执行用户配置的命令，
//! 支持阻止 / 批准 / 透传。命令经 stdin 收 JSON payload，exit code 2 = Block，
//! 其余 = Pass（stdout JSON 解析后续扩展）。本模块为框架，执行点由 loop_runner 接入。

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// Hook 事件类型（对标 Claude Code HookEvent）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookEvent {
    /// 工具执行前（可阻止 / 批准跳过权限）
    PreToolUse,
    /// 工具执行后
    PostToolUse,
    /// agent 停止（完成 / 取消）
    Stop,
    /// 用户提交消息
    UserPromptSubmit,
}

/// Hook 执行结果
#[derive(Debug, Clone)]
pub enum HookOutcome {
    /// 放行
    Pass,
    /// 阻止（带原因，回灌模型/用户）
    Block(String),
    /// 批准（PreToolUse 时跳过权限询问）
    Approve,
}

/// 单条 Hook 配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookConfig {
    pub event: HookEvent,
    /// 要执行的命令（stdin 收 JSON payload）
    pub command: String,
    /// 工具名匹配（PreToolUse/PostToolUse 用，如 "shell_exec"、"file_*"），None = 全部
    #[serde(default)]
    pub matcher: Option<String>,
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

    /// 运行某事件的所有 hook：任一 Block → Block；任一 Approve → Approve；否则 Pass。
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
        let mut outcome = HookOutcome::Pass;
        for h in hooks {
            if let (Some(m), Some(tn)) = (&h.matcher, tool_name) {
                if !glob_match(m, tn) {
                    continue;
                }
            }
            match run_hook(&h.command, payload).await {
                Ok(HookOutcome::Block(msg)) => return HookOutcome::Block(msg),
                Ok(HookOutcome::Approve) => outcome = HookOutcome::Approve,
                Ok(HookOutcome::Pass) => {}
                Err(_) => {} // hook 执行失败不阻断主流程
            }
        }
        outcome
    }
}

/// 执行单个 hook 命令：stdin 喂 JSON payload，exit code 2 = Block，0 = Pass，3 = Approve。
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
        Some(3) => HookOutcome::Approve,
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
