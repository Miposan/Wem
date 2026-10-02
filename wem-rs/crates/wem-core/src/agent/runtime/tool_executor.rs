//! 工具执行
//!
//! 权限检查 → 并发分批 → 审批 → 执行单工具（含 Pre/PostToolUse hooks、超大输出落盘）。
//! 能力面分派在这里：ToolEntry 的 fs/shell 视角供判定链取路径、命令、自检结论；
//! summary 由工具生成，随结果返回（loop_runner 转成 ToolCallEnd 事件）。

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use futures::{FutureExt, StreamExt};
use tokio::sync::Mutex;

use super::loop_runner::{AgentLoop, PendingToolCall, MAX_TOOL_CONCURRENCY};
use wem_protocol::event::{AgentEvent, AgentState};
use wem_protocol::permission::{ApprovalDecision, Decision, DecisionReason};

use crate::agent::permission::ToolCall;
use super::agent::{PendingApproval, PendingQuestion};
use crate::agent::tools::{ToolEnv, ToolEntry, ToolIdent, ToolResources, ToolResult, plain_summary};

/// 一次工具调用的完整产出：结果 + 工具给的界面摘要（随 ToolCallEnd 事件发出）
pub(crate) struct ToolCallOutcome {
    pub id: String,
    pub result: ToolResult,
    pub summary: String,
}

impl AgentLoop {
    /// 执行工具调用（含权限检查、并发分批、审批）。
    /// 工作目录与工具白名单是执行侧要素（agent 级配置），不进 StepInput——
    /// 那是模型调用的输入包；这里从 runtime 现取（短锁，本步内不变）
    pub(crate) async fn execute_tools(
        &self,
        tool_calls: &[&PendingToolCall],
        session_id: &str,
    ) -> Vec<ToolCallOutcome> {
        let (working_dir, allowed_tools) = {
            let rt = self.runtime.lock().await;
            (rt.config.working_dir.clone(), rt.config.allowed_tools.clone())
        };
        let working_dir = working_dir.as_path();
        let allowed_set: HashSet<&str> = allowed_tools.iter().map(String::as_str).collect();
        let restricted = !allowed_set.is_empty();

        // Phase 1: 权限检查 + 输入校验（串行，按模型给出的顺序——判定顺序测试的依据）
        enum Scheduled<'a> {
            // Auto(tc, args, concurrency_safe)：可执行，cs 决定并入并发批还是串行
            Auto(&'a PendingToolCall, serde_json::Value, bool),
            Ask(&'a PendingToolCall, serde_json::Value, Decision),
            Denied(&'a PendingToolCall),
            Blocked(&'a PendingToolCall),
            Invalid(&'a PendingToolCall, String), // args 解析 / 校验失败，错误回灌模型
        }

        let mut scheduled = Vec::with_capacity(tool_calls.len());
        {
            let mut gate = self.permission.lock().await;
            for tc in tool_calls {
                // args 解析：失败直接回灌错误（修早期 unwrap_or(Null) 静默吞）
                let args_val: serde_json::Value = match serde_json::from_str(&tc.args_json) {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = self.event_tx.send(AgentEvent::ToolCallBegin {
                            id: tc.id.clone(),
                            name: tc.name.clone(),
                            args: serde_json::Value::Null,
                        });
                        scheduled.push(Scheduled::Invalid(
                            tc,
                            format!("Invalid JSON args for {}: {}", tc.name, e),
                        ));
                        continue;
                    }
                };

                let _ = self.event_tx.send(AgentEvent::ToolCallBegin {
                    id: tc.id.clone(),
                    name: tc.name.clone(),
                    args: args_val.clone(),
                });

                if restricted && !allowed_set.contains(tc.name.as_str()) {
                    scheduled.push(Scheduled::Blocked(tc));
                    continue;
                }

                let decision = match self.tools.get(&tc.name) {
                    Some(entry) => {
                        // validate_input（独立阶段，权限之前；失败回灌模型）
                        if let Err(msg) = entry.tool.validate_input(&args_val) {
                            scheduled.push(Scheduled::Invalid(tc, msg));
                            continue;
                        }
                        // 能力面提取：路径（FsTool）+ 命令/自检（ShellTool）
                        let paths: Vec<std::path::PathBuf> = entry
                            .fs
                            .as_ref()
                            .map(|f| f.path_targets(&args_val, working_dir))
                            .unwrap_or_default();
                        let command = entry.shell.as_ref().and_then(|s| s.command_target(&args_val));
                        // 危险判定的组装只在这一处：shell 工具从命令查识别器，
                        // MCP 读注册时登记的静态标志（destructiveHint）
                        let verdict = command
                            .as_deref()
                            .and_then(crate::agent::tools::danger::confirm_for)
                            .or_else(|| entry.static_verdict.clone());
                        let call = ToolCall {
                            name: &tc.name,
                            paths: &paths,
                            command: command.as_deref(),
                            verdict,
                        };
                        let decision = gate.check(&call);
                        // 权限判定留痕（可观测 3.9）：allow 走 debug（量大），
                        // deny/ask 走 info（事后复盘的关键节点）
                        match &decision {
                            Decision::Allow { .. } => {
                                tracing::debug!(tool = %tc.name, "permission: allow")
                            }
                            Decision::Deny { reason, .. } => {
                                tracing::info!(tool = %tc.name, reason = ?reason, "permission: deny")
                            }
                            Decision::Ask { .. } => {
                                tracing::info!(tool = %tc.name, "permission: ask")
                            }
                        }
                        decision
                    }
                    None => Decision::Deny {
                        message: format!("Unknown tool: {}", tc.name),
                        reason: DecisionReason::Default,
                    },
                };
                match decision {
                    Decision::Allow { .. } => {
                        let cs = self
                            .tools
                            .get(&tc.name)
                            .map(|e| e.tool.is_concurrency_safe(&args_val))
                            .unwrap_or(false);
                        scheduled.push(Scheduled::Auto(tc, args_val, cs));
                    }
                    Decision::Deny { .. } => scheduled.push(Scheduled::Denied(tc)),
                    Decision::Ask { .. } => scheduled.push(Scheduled::Ask(tc, args_val, decision)),
                }
            }
        }

        let mut results: Vec<ToolCallOutcome> = Vec::new();

        // Phase 2a: Auto 工具按 is_concurrency_safe 分批
        //   连续 concurrency_safe 的并入并发批（buffer_unordered 限并发），
        //   否则各自串行（写类不并行，避免竞争）
        let auto: Vec<(&PendingToolCall, &serde_json::Value, bool)> = scheduled
            .iter()
            .filter_map(|s| match s {
                Scheduled::Auto(tc, args, cs) => Some((*tc, args, *cs)),
                _ => None,
            })
            .collect();

        let mut i = 0;
        while i < auto.len() {
            if auto[i].2 {
                // 收集连续 concurrency_safe 的为一批，并发执行
                let mut j = i;
                while j < auto.len() && auto[j].2 {
                    j += 1;
                }
                // 并发批与取消赛跑：取消到达时先收编已就绪的结果（已完成的
                // 事实保留），未完成的不再等待——连同后续批与串行项由收尾
                // 统一补「已取消」。MCP / 网络类工具不检查取消，这是它们
                // 唯一的可中断出口。buffer_unordered 保持既有并发上限
                let futs: Vec<_> = auto[i..j]
                    .iter()
                    .map(|(tc, args, _)| {
                        self.execute_single_tool(
                            tc.id.clone(),
                            tc.name.clone(),
                            (*args).clone(),
                            working_dir,
                            session_id,
                        )
                    })
                    .collect();
                let mut stream = futures::stream::iter(futs)
                    .buffer_unordered(MAX_TOOL_CONCURRENCY);
                let cancelled = loop {
                    tokio::select! {
                        biased;
                        _ = self.cancel.cancelled() => break true,
                        r = stream.next() => match r {
                            Some(outcome) => results.push(outcome),
                            None => break false, // 批内全部完成
                        },
                    }
                };
                if cancelled {
                    // 收编所有已就绪的结果（now_or_never 不阻塞：Pending/Empty
                    // 即停）；其余未完成的 future 随 stream 丢弃——IO 中的
                    // future drop 即释放，无需逐任务 abort
                    while let Some(Some(r)) = stream.next().now_or_never() {
                        results.push(r);
                    }
                    break;
                }
                i = j;
            } else {
                // 串行（写类）：取消后不再启动新工具
                if self.cancel.is_cancelled() {
                    break;
                }
                let (tc, args, _) = auto[i];
                let r = self
                    .execute_single_tool(
                        tc.id.clone(),
                        tc.name.clone(),
                        (*args).clone(),
                        working_dir,
                        session_id,
                    )
                    .await;
                results.push(r);
                i += 1;
            }
        }

        // Phase 2b: Blocked / Denied / Invalid 即时处理
        for s in &scheduled {
            match s {
                Scheduled::Blocked(tc) => {
                    results.push(ToolCallOutcome {
                        id: tc.id.clone(),
                        result: ToolResult::denied(format!(
                            "Tool '{}' is not allowed in this session",
                            tc.name
                        )),
                        summary: format!("工具 {} 不在本会话可用列表", tc.name),
                    });
                }
                Scheduled::Denied(tc) => {
                    results.push(ToolCallOutcome {
                        id: tc.id.clone(),
                        result: ToolResult::denied(format!("Permission denied for tool: {}", tc.name)),
                        summary: format!("工具 {} 被拒绝", tc.name),
                    });
                }
                Scheduled::Invalid(tc, msg) => {
                    results.push(ToolCallOutcome {
                        id: tc.id.clone(),
                        result: ToolResult::error(msg.clone()),
                        summary: format!("调用 {} 参数无效", tc.name),
                    });
                }
                _ => {}
            }
        }

        // Phase 2c: 顺序处理 Ask（需要用户交互，无法并行）。
        // 取消后剩余的 Ask 不再等待用户——由收尾统一补「已取消」
        for s in &scheduled {
            if self.cancel.is_cancelled() {
                break;
            }
            if let Scheduled::Ask(tc, args_val, decision) = s {
                let result = self
                    .handle_ask_permission(tc, args_val, working_dir, session_id, decision.clone())
                    .await;
                results.push(result);
            }
        }

        // 收尾：取消导致未执行的调用补「已取消」——每个 tool_use 必须有配对
        // 的 tool_result（协议不变量），模型下一轮也明确知道哪些调用没跑。
        // 走 Denied 三态（不计连续失败，这不是工具出错）
        let missing: Vec<(String, String)> = {
            let done: HashSet<&str> = results.iter().map(|r| r.id.as_str()).collect();
            tool_calls
                .iter()
                .filter(|tc| !done.contains(tc.id.as_str()))
                .map(|tc| (tc.id.clone(), tc.name.clone()))
                .collect()
        };
        for (id, name) in missing {
            results.push(ToolCallOutcome {
                id,
                result: ToolResult::denied(
                    "Cancelled: the run was aborted before this tool executed".to_string(),
                ),
                summary: format!("工具 {} 已取消", name),
            });
        }

        results
    }

    /// 执行单个工具调用（壳：计时 + 收口日志；本体在 _inner）
    async fn execute_single_tool(
        &self,
        id: String,
        name: String,
        args: serde_json::Value,
        working_dir: &std::path::Path,
        session_id: &str,
    ) -> ToolCallOutcome {
        let started = std::time::Instant::now();
        let outcome = self
            .execute_single_tool_inner(id, name.clone(), args, working_dir, session_id)
            .await;
        // 每次工具调用一条结构化记录（可观测 3.9）：名称/耗时/成败/字节数
        tracing::info!(
            tool = %name,
            elapsed_ms = started.elapsed().as_millis() as u64,
            is_error = outcome.result.is_error(),
            bytes = outcome.result.content.len(),
            "tool call"
        );
        outcome
    }

    /// 执行单个工具调用本体（含 Pre/PostToolUse hooks、超大输出落盘、界面摘要）。
    async fn execute_single_tool_inner(
        &self,
        id: String,
        name: String,
        args: serde_json::Value,
        working_dir: &std::path::Path,
        session_id: &str,
    ) -> ToolCallOutcome {
        // PreToolUse hook（对标 Claude Code，工具执行前用户命令可阻止）。
        // payload 扩全（hook 协议 2026-10-02）：event / session_id / cwd /
        // tool / tool_input——脚本做实质检查（拦命令、审参数）要看得见上下文
        let pre_payload = serde_json::json!({
            "event": "pre_tool_use",
            "session_id": session_id,
            "cwd": working_dir.to_string_lossy(),
            "tool": &name,
            "tool_input": &args,
        });
        // hook 集合热重载：调用前克隆当前快照。clone-on-read 是有意设计——
        // 同一工具的 Pre/Post 判定用同一份 hook 集合（中途 reload 不影响进行中的
        // 工具），且 std RwLock guard 不能跨 await
        let hooks = self.hooks.read().expect("hooks lock poisoned").clone();
        let pre = hooks
            .run(crate::agent::hooks::HookEvent::PreToolUse, Some(&name), &pre_payload)
            .await;
        match pre.decision {
            crate::agent::hooks::HookDecision::Block(msg) => {
                return ToolCallOutcome {
                    id,
                    result: ToolResult::error(format!("blocked by PreToolUse hook: {}", msg)),
                    summary: format!("{name} 被 PreToolUse hook 阻止"),
                };
            }
            crate::agent::hooks::HookDecision::Ask(msg) => {
                // hook 的强制询问：v1 记录（判定链集成随后续批次——06 文档注记）
                tracing::warn!(tool = %name, reason = %msg, "PreToolUse hook 请求询问（暂按放行继续）");
            }
            crate::agent::hooks::HookDecision::Pass => {}
        }
        // Pre 的 additionalContext 暂无附着点（结果还没产生）——留痕不静默
        if let Some(ctx) = &pre.additional_context {
            tracing::debug!(context = %ctx, "PreToolUse additionalContext（暂无回灌通道）");
        }
        let entry: Option<ToolEntry> = self.tools.get(&name);
        let mut result = match &entry {
            Some(e) => {
                let ctx = self.build_tool_context(working_dir, session_id, id.clone()).await;
                // 工具 panic 隔离：单个工具内部 panic 不拖垮整批与循环，
                // 转成普通错误结果（配对、连续失败计数、UI 展示全部照常）
                match futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(
                    e.tool.execute(args.clone(), &ctx),
                ))
                .await
                {
                    Ok(r) => r,
                    Err(payload) => {
                        let reason = super::loop_runner::panic_message(&payload);
                        tracing::error!(tool = %name, reason = %reason, "tool panicked");
                        ToolResult::error(format!("Tool '{}' panicked internally: {}", name, reason))
                    }
                }
            }
            None => ToolResult::error(format!("Unknown tool: {}", name)),
        };
        // 超大输出落盘（对标 Claude Code maxResultSizeChars），避免撑爆上下文窗口。
        // 成功与失败结果都截断——失败的 shell_exec（编译错误墙/崩溃转储）输出可能上 MB，
        // 若只截成功，一次失败就能塞满上下文窗口。
        if let Some(e) = &entry {
            let max = e.tool.max_result_chars();
            if result.content.len() > max {
                // 全文写会话数据目录（与聚合 spill 同一生命周期：随会话销毁
                // 清理；此前在系统临时目录、无清理且重启后路径失效）
                let dir = wem_protocol::paths::data_root()
                    .join("sessions")
                    .join(session_id)
                    .join("tools");
                let saved = std::fs::create_dir_all(&dir)
                    .and_then(|_| {
                        let path = dir.join(format!("{}.txt", uuid::Uuid::new_v4()));
                        std::fs::write(&path, &result.content).map(|_| path)
                    })
                    .ok();
                if let Some(path) = saved {
                    let total = result.content.len();
                    let cut = result.content.floor_char_boundary(max);
                    let preview = result.content[..cut].to_string();
                    result.content = format!(
                        "{}\n\n[... truncated ({} chars), full output saved to: {}]",
                        preview,
                        total,
                        path.display()
                    );
                }
            }
        }
        // PostToolUse hook（对标 Claude Code，工具执行后通知）。
        // 输出带尾部截断（全文可能上 MB，hook 只要判断结果）
        let output_tail = {
            let cap = result.content.floor_char_boundary(result.content.len().min(2_000));
            result.content[..cap].to_string()
        };
        let post_payload = serde_json::json!({
            "event": "post_tool_use",
            "session_id": session_id,
            "cwd": working_dir.to_string_lossy(),
            "tool": &name,
            "tool_input": &args,
            "tool_result": output_tail,
            "is_error": result.is_error(),
        });
        let post = hooks
            .run(crate::agent::hooks::HookEvent::PostToolUse, Some(&name), &post_payload)
            .await;
        // 「改完自动检查」：hook 的输出与 additionalContext 作为附加内容
        // 回灌模型——检查失败的输出出现在该工具的结果里，模型下一轮据此修正
        //（规则层的验证要求见行为准则；这里是机制抓手）
        if let Some(output) = post.output {
            result.content.push_str("\n\n[hook output]\n");
            result.content.push_str(&output);
        }
        if let Some(ctx) = post.additional_context {
            result.content.push_str("\n\n[hook context]\n");
            result.content.push_str(&ctx);
        }
        // 界面摘要：工具自己说这一次干了什么（无工具可用时退化为内容截断）
        let summary = match &entry {
            Some(e) => e.tool.summary(&args, &result),
            None => plain_summary(&result),
        };
        ToolCallOutcome { id, result, summary }
    }

    /// 处理 Ask 权限的工具调用（审批 UI 等待 → 落规则 → 执行）。
    async fn handle_ask_permission(
        &self,
        tc: &PendingToolCall,
        args_val: &serde_json::Value,
        working_dir: &std::path::Path,
        session_id: &str,
        decision: Decision,
    ) -> ToolCallOutcome {
        // 从 Ask 决策提取说明/原因/建议，随事件广播给前端/CLI 呈现
        let (message, reason, suggestions) = match &decision {
            Decision::Ask { message, reason, suggestions } => {
                (message.clone(), reason.clone(), suggestions.clone())
            }
            // 非 Ask 决策不应进入此函数，兜底
            _ => ("需要确认".to_string(), DecisionReason::Default, Vec::new()),
        };

        let (approval_tx, approval_rx) = tokio::sync::oneshot::channel::<ApprovalDecision>();
        {
            let mut rt = self.runtime.lock().await;
            if rt.pending_approval.is_some() {
                return ToolCallOutcome {
                    id: tc.id.clone(),
                    result: ToolResult::error("Another tool approval is already pending"),
                    summary: format!("{} 审批冲突（已有挂起审批）", tc.name),
                };
            }
            rt.pending_approval = Some(PendingApproval {
                tool_name: tc.name.clone(),
                args: args_val.clone(),
                tx: approval_tx,
            });
            rt.set_state(AgentState::WaitingApproval);
        }

        let _ = self.event_tx.send(AgentEvent::PermissionRequired {
            tool_name: tc.name.clone(),
            args: args_val.clone(),
            message,
            reason,
            suggestions,
        });

        // 等待用户审批；取消/超时/通道关闭一律视为 Deny（fail-safe）
        let approval: ApprovalDecision = tokio::select! {
            _ = self.cancel.cancelled() => ApprovalDecision::Deny,
            recv = tokio::time::timeout(Duration::from_secs(120), approval_rx) => match recv {
                Ok(Ok(dec)) => dec,
                _ => ApprovalDecision::Deny,
            },
        };

        {
            let mut rt = self.runtime.lock().await;
            rt.pending_approval = None;
            if rt.state == AgentState::WaitingApproval {
                rt.set_state(AgentState::Running);
            }
        }

        // 落规则（AllowAlways / DenyAlways 生效，AllowOnce / Deny 无副作用）
        {
            let mut gate = self.permission.lock().await;
            gate.apply_approval(&approval);
        }

        let allowed = matches!(
            approval,
            ApprovalDecision::AllowOnce | ApprovalDecision::AllowAlways { .. }
        );
        if !allowed {
            return ToolCallOutcome {
                id: tc.id.clone(),
                result: ToolResult::denied(format!("Permission denied for tool: {}", tc.name)),
                summary: format!("工具 {} 被用户拒绝", tc.name),
            };
        }

        let entry = self.tools.get(&tc.name);
        let result = match &entry {
            Some(e) => {
                let ctx = self.build_tool_context(working_dir, session_id, tc.id.clone()).await;
                e.tool.execute(args_val.clone(), &ctx).await
            }
            None => ToolResult::error(format!("Unknown tool: {}", tc.name)),
        };
        let summary = match &entry {
            Some(e) => e.tool.summary(args_val, &result),
            None => plain_summary(&result),
        };
        ToolCallOutcome { id: tc.id.clone(), result, summary }
    }

    /// 构造工具执行上下文（Auto 并发批 + Ask 审批后两条执行路径共用，消除重复构造）。
    /// context 用量从 ContextManager 快照取（单一真数）。
    async fn build_tool_context(&self, working_dir: &std::path::Path, session_id: &str, call_id: String) -> ToolContext {
        let snap = self.context_manager.lock().await.snapshot();
        let session_cancel = self.runtime.lock().await.session_cancel.clone();
        ToolContext {
            ident: ToolIdent {
                call_id,
                session_id: session_id.to_string(),
                agent_id: self.agent_id.clone().unwrap_or_else(|| "main".to_string()),
            },
            env: ToolEnv {
                working_dir: working_dir.to_path_buf(),
                cancel: self.cancel.clone(),
                session_cancel,
                context_used: snap.used,
                context_max: snap.max,
            },
            resources: ToolResources {
                exec: self.tools.exec_manager(),
                background: self.tools.background_manager(),
                tasks: self.tools.task_registry(),
                file_tracker: self.tools.file_tracker(),
                store: self.tools.store(),
                plan: {
                    // 计划出口：一个动作两处——落会话事实（恢复重放用）+
                    // 广播 UI 事件（步骤进度条）。actor 是执行者（主/子）
                    let persist = self.persist_fn.clone();
                    let tx = self.event_tx.clone();
                    let actor = self
                        .agent_id
                        .clone()
                        .unwrap_or_else(|| crate::agent::sessions::MAIN_ACTOR.to_string());
                    std::sync::Arc::new(move |plan: Vec<wem_protocol::event::PlanStep>| {
                        persist(
                            &actor,
                            crate::agent::sessions::SessionEvent::PlanUpdated { plan: plan.clone() },
                        );
                        let _ = tx.send(wem_protocol::event::AgentEvent::PlanUpdated { plan });
                    })
                },
                ask: std::sync::Arc::new(LoopAskSink {
                    runtime: self.runtime.clone(),
                    event_tx: self.event_tx.clone(),
                    cancel: self.cancel.clone(),
                }),
                snapshot: {
                    // 快照出口：本轮首次编辑时开点、同文件只存一次——存的是
                    // 「本轮起点」的原文（撤销语义 = 退回本轮之前）。存储失败
                    // 静默放弃：快照是安全带，不能阻塞编辑本身
                    let store = crate::agent::sessions::SnapshotStore::new(session_id);
                    let state = self.snapshot_state.clone();
                    std::sync::Arc::new(move |path: &std::path::Path| {
                        let Ok(mut guard) = state.lock() else { return };
                        if guard.is_none() {
                            match store.open_point() {
                                Some(point) => {
                                    *guard = Some((point, std::collections::HashSet::new()))
                                }
                                None => return,
                            }
                        }
                        let Some((point, seen)) = guard.as_mut() else { return };
                        if !seen.insert(path.to_path_buf()) {
                            return;
                        }
                        store.save_file(point, path);
                    })
                },
            },
            progress: self.event_tx.clone(),
        }
    }

}

/// AskSink 的 runtime 实现（ask_user 的等待端）：与审批
///（handle_ask_permission）同构——挂起槽 + 事件广播 + select 等待。
/// 提问超时/取消按「未回答」返回（无安全含义，与审批的 fail-safe Deny 不同）
struct LoopAskSink {
    runtime: Arc<Mutex<crate::agent::runtime::AgentRuntime>>,
    event_tx: tokio::sync::broadcast::Sender<AgentEvent>,
    cancel: tokio_util::sync::CancellationToken,
}

#[async_trait::async_trait]
impl crate::agent::tools::AskSink for LoopAskSink {
    async fn ask(&self, questions: Vec<wem_protocol::event::UserQuestion>) -> Option<Vec<usize>> {
        let (tx, rx) = tokio::sync::oneshot::channel::<Vec<usize>>();
        {
            let mut rt = self.runtime.lock().await;
            // 已有挂起交互（审批或另一提问）不排队：按未回答返回，模型可稍后重试
            if rt.pending_question.is_some() || rt.pending_approval.is_some() {
                return None;
            }
            rt.pending_question = Some(PendingQuestion { tx });
            rt.set_state(AgentState::WaitingApproval);
        }
        let _ = self.event_tx.send(AgentEvent::UserQuestionRequired { questions });

        // 10 分钟窗口（用户可能离开很久）；取消/超时/通道关闭一律按未回答
        let answer = tokio::select! {
            _ = self.cancel.cancelled() => None,
            recv = tokio::time::timeout(Duration::from_secs(600), rx) => recv.ok().and_then(|r| r.ok()),
        };
        {
            let mut rt = self.runtime.lock().await;
            rt.pending_question = None;
            if rt.state == AgentState::WaitingApproval {
                rt.set_state(AgentState::Running);
            }
        }
        answer
    }
}

use crate::agent::tools::ToolContext;
