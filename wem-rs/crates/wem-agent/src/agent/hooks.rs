//! 生命周期 Hooks —— 对标 Claude Code 的 registeredHooks
//!
//! 协议：
//! - stdin 喂完整 payload：{"event", "session_id", "cwd", "tool", "tool_input", "tool_result"?}
//! - 退出码三级：0 = 放行；1 = 给用户看的错误（显示不阻断）；2 = 给模型的阻塞错误
//! - stdout 以 { 开头时尝试 JSON 决策：
//!   {"decision": "block"|"approve"|"ask", "reason", "updatedInput"?, "additionalContext"?}
//!   - block → 同 exit 2（收窄）
//!   - ask → 强制询问（收窄：hook 只能收紧，approve 记录但忽略——不变量）
//!   - additionalContext → 作为附加内容回灌模型
//! - 单 hook 超时（默认 10s，按执行失败处理）——脚本挂死不拖死工具批次；
//!   失败/超时在把关事件（PreToolUse）上按拒绝、在旁听事件上按放行，
//!   判据是 HookEvent::gates_execution
//! - matcher：globset 工具名过滤，spawn 之前完成

use std::collections::HashMap;

/// Hook 事件类型（对标 Claude Code HookEvent）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HookEvent {
    /// 工具执行前（可阻止 / 强制询问）
    PreToolUse,
    /// 工具执行后（stdout 回灌模型——「改完自动检查」通道）
    PostToolUse,
    /// 模型想结束运行（block = 强制继续——测试闸门；连续 3 次 deny 后放行防锁死）
    Stop,
}

impl HookEvent {
    /// 该事件是否把关（结论决定这次调用跑不跑）。
    ///
    /// 只有 PreToolUse 是把关点：hook 失败或超时时按拒绝处理——检查没跑成，
    /// 就证明不了这次调用可放行，放过去等于给挂死的脚本留一个静默绕过口。
    /// 其余事件旁听（回灌检查输出、要求继续），失败或超时按放行处理：它们缺的
    /// 只是附加信息，不改变任何权限结论，不该因此卡死工具批次或运行收尾
    pub fn gates_execution(self) -> bool {
        matches!(self, Self::PreToolUse)
    }
}

/// 单条 Hook 配置（内核要用的那一份；配置文件形状在 wem-protocol 的 settings/hooks）
#[derive(Debug, Clone)]
pub struct HookConfig {
    pub event: HookEvent,
    /// 要执行的命令（stdin 收 JSON payload）
    pub command: String,
    /// 工具名匹配（PreToolUse/PostToolUse 用，如 "shell_exec"、"file_*"），None = 全部
    pub matcher: Option<String>,
}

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
    /// 强制询问（hook 只能收紧——把这次调用交给权限引擎的审批通道，
    /// 与引擎自己判出的 Ask 同一条路：取消/超时/无通道一律按拒绝）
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

    /// 该事件是否配置了 hook（Stop 等路径避免无谓构造 payload）
    pub fn has_hooks_for(&self, event: HookEvent) -> bool {
        self.by_event.get(&event).is_some_and(|v| !v.is_empty())
    }

    /// 运行某事件的所有 hook：任一 Block → Block（最先者胜）；否则 Pass。
    /// 输出（stdout）与 additionalContext 聚合携带。
    /// tool_name 用于 PreToolUse/PostToolUse 的 matcher 过滤。
    /// 单个 hook 执行失败（含超时）时，把关事件直接 Block、旁听事件只留痕——
    /// 见 failure_outcome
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

/// hook 执行失败（含超时）的判定：把关事件按拒绝（fail-closed），旁听事件按放行。
///
/// 分两档的判据不是宽容与否，而是「缺了这个结论会怎样」：PreToolUse 的结论就是
/// 这次调用能不能跑，缺了就无从证明，只能拒绝；PostToolUse / Stop 只是补充信息
fn failure_outcome(event: HookEvent, reason: String) -> HookOutcome {
    if event.gates_execution() {
        return HookOutcome {
            decision: HookDecision::Block(format!("hook 执行失败：{reason}")),
            output: None,
            additional_context: None,
        };
    }
    HookOutcome::pass()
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
            // 超时：杀整棵树。只杀 cmd 的话，powershell 这类孙进程仍然活着并
            // 占着管道写端，读管道的任务要等它自己退出——「10 秒超时实际等满
            // 30 秒」就是这么来的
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

/// glob 匹配（matcher 用，如 "file_*" 匹配 "read_file"）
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

    /// 失败/超时的判定按事件分档：把关事件（PreToolUse）按拒绝，旁听事件按放行。
    /// 这一档是 PreToolUse 的全部意义所在——超时当放行等于给挂死的脚本一个
    /// 静默绕过口
    #[test]
    fn hook_failure_follows_event_gate() {
        assert!(matches!(
            failure_outcome(HookEvent::PreToolUse, "timeout".into()).decision,
            HookDecision::Block(_)
        ));
        assert!(matches!(
            failure_outcome(HookEvent::PostToolUse, "timeout".into()).decision,
            HookDecision::Pass
        ));
        assert!(matches!(
            failure_outcome(HookEvent::Stop, "timeout".into()).decision,
            HookDecision::Pass
        ));
    }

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
