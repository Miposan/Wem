//! 工具执行
//!
//! 权限检查 + PreToolUse hook → 并发分批 → 审批 → 执行单工具（含 PostToolUse
//! hook、超大输出落盘）。
//! 工具执行链只提取事实；路径、命令、来源提示怎样变成 Allow / Ask / Deny
//! 全部归 PermissionEngine；
//! summary 由工具生成，随结果返回（loop_runner 转成 ToolCallEnd 事件）。

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use futures::{FutureExt, StreamExt};
use tokio::sync::Mutex;

use super::loop_runner::{AgentLoop, MAX_TOOL_CONCURRENCY, PendingToolCall};
use crate::agent::event_stream::AgentEventStream;
use wem_protocol::agent::event::{AgentEvent, AgentRunState};
use wem_protocol::agent::permission::{ApprovalDecision, Decision, DecisionReason};

use super::agent::{PendingApproval, PendingInteraction, PendingQuestion};
use crate::agent::permission::ToolFacts;
use crate::agent::tools::interface::DEFAULT_RESULT_SPILL_LIMIT_CHARS;
use crate::agent::tools::{
    AgentToolSet, ToolContext, ToolEntry, ToolEnv, ToolIdent, ToolResources, ToolResult,
    plain_summary,
};

/// 一次工具调用的完整产出：结果 + 工具给的界面摘要（随 ToolCallEnd 事件发出）
pub(crate) struct ToolCallOutcome {
    pub id: String,
    pub result: ToolResult,
    pub summary: String,
}

/// 过了参数关的一次调用：解析好的参数，和给模型看的纠正说明（没有就不带）
struct Ready<'a> {
    call: &'a PendingToolCall,
    args: serde_json::Value,
    note: Option<String>,
}

/// 过了权限引擎、还没过 PreToolUse 钩子的调用
struct Candidate<'a> {
    ready: Ready<'a>,
    entry: &'a ToolEntry,
    decision: Decision,
}

/// 一次调用判定的去向。这次调用能不能跑，只在判定阶段出结论，执行阶段照着它走
enum Scheduled<'a> {
    /// 可以执行；能不能和别人同时跑，决定它进并发批还是排队
    Auto {
        ready: Ready<'a>,
        concurrency_safe: bool,
    },
    /// 要先问用户
    Ask {
        ready: Ready<'a>,
        decision: Decision,
    },
    /// 被拒绝，带一句回灌模型的话。权限规则与钩子各有各的说法
    Denied {
        call: &'a PendingToolCall,
        reason: String,
    },
    /// 工具不在本步的工具集里
    Unknown(&'a PendingToolCall),
    /// 参数解析或校验没过
    Invalid {
        call: &'a PendingToolCall,
        message: String,
    },
}

/// 几处纠正说明合成一句，用分号隔开
fn merge_notes(first: Option<String>, second: Option<String>) -> Option<String> {
    match (first, second) {
        (Some(first), Some(second)) => Some(format!("{first}；{second}")),
        (Some(first), None) => Some(first),
        (None, second) => second,
    }
}

/// 这个工具的用法说明；名字不在工具集里就没有
fn usage_hint_for(tool_set: &AgentToolSet, name: &str) -> String {
    tool_set
        .get(name)
        .map(|entry| crate::agent::tools::args::usage_hint(entry.tool()))
        .unwrap_or_default()
}

/// 被拒绝、工具不存在、参数无效的调用各回一条结果。名字写错时附最近邻的建议：
/// read、read_file 这类近似名是模型的常见失误，让模型下一步就能自纠，而不是接着猜
fn refused_outcomes(scheduled: &[Scheduled<'_>], tool_set: &AgentToolSet) -> Vec<ToolCallOutcome> {
    let available = available_tools(tool_set);
    scheduled
        .iter()
        .filter_map(|item| {
            let (call, result, summary) = match item {
                // 措辞必须说「这个工具不存在」：说成「当前步骤不可用」，模型会以为
                // 换个时机就能用，于是反复重试同一个错名
                Scheduled::Unknown(call) => (
                    call,
                    ToolResult::denied(format!(
                        "Unknown tool '{}' for this agent.{}",
                        call.name,
                        tool_hint(&call.name, &available).unwrap_or_default()
                    )),
                    format!("工具 {} 不在当前 Agent 可用集合", call.name),
                ),
                // 理由由判定点写好。能走到权限拒绝的工具名必然在集合里，仍然过一遍
                // 纠错，是为了「任何拒绝回灌都带纠错」不靠调用点自觉
                Scheduled::Denied { call, reason } => (
                    call,
                    ToolResult::denied(format!(
                        "{reason}{}",
                        tool_hint(&call.name, &available).unwrap_or_default()
                    )),
                    format!("工具 {} 被拒绝", call.name),
                ),
                // 参数解析失败时名字也可能是错的（把参数写进名字的那种调用），同样补建议
                Scheduled::Invalid { call, message } => (
                    call,
                    ToolResult::error(format!(
                        "{message}{}",
                        tool_hint(&call.name, &available).unwrap_or_default()
                    )),
                    format!("调用 {} 参数无效", call.name),
                ),
                _ => return None,
            };
            Some(ToolCallOutcome {
                id: call.id.clone(),
                result,
                summary,
            })
        })
        .collect()
}

/// 取消导致没执行的调用补「已取消」。每个调用必须有配对的结果，这是协议的不变量，
/// 模型下一轮也据此知道哪些没跑。走拒绝这一档，不计入连续失败：这不是工具出错
fn fill_cancelled(tool_calls: &[PendingToolCall], results: &mut Vec<ToolCallOutcome>) {
    let done: HashSet<String> = results.iter().map(|outcome| outcome.id.clone()).collect();
    results.extend(
        tool_calls
            .iter()
            .filter(|call| !done.contains(&call.id))
            .map(|call| ToolCallOutcome {
                id: call.id.clone(),
                result: ToolResult::denied(
                    "Cancelled: the run was aborted before this tool executed".to_string(),
                ),
                summary: format!("工具 {} 已取消", call.name),
            }),
    );
}

impl AgentLoop {
    /// 执行一步里的工具调用。先给每个调用出一条「能不能跑」的结论，再照着结论执行：
    /// 能跑的按能否并发分批，要问用户的依次问，被拒绝和不存在的直接回结果。
    /// 工具集合来自本 Step 的上下文快照；工作目录仍从 runtime 现取
    pub(crate) async fn execute_tools(
        &self,
        tool_calls: &[PendingToolCall],
        session_id: &str,
        tool_set: &AgentToolSet,
    ) -> Vec<ToolCallOutcome> {
        let working_dir = self.runtime.lock().await.config.working_dir.clone();
        let working_dir = working_dir.as_path();
        let scheduled = self
            .schedule_calls(tool_calls, session_id, tool_set, working_dir)
            .await;
        self.run_scheduled(&scheduled, tool_calls, tool_set, working_dir, session_id)
            .await
    }

    /// 判定每个调用能不能跑，分两趟。权限判定要拿闸门的锁，同步、快；钩子要起子进程，
    /// 可能挂上十秒。锁内不跑子进程，否则一条慢脚本会让整个会话的权限判定一起等
    async fn schedule_calls<'a>(
        &self,
        tool_calls: &'a [PendingToolCall],
        session_id: &str,
        tool_set: &'a AgentToolSet,
        working_dir: &std::path::Path,
    ) -> Vec<Scheduled<'a>> {
        let (mut scheduled, candidates) = self.gate_calls(tool_calls, tool_set, working_dir).await;
        self.apply_pre_hooks(candidates, session_id, working_dir, &mut scheduled)
            .await;
        scheduled
    }

    /// 第一趟，拿着权限闸门的锁：解析并校验参数，再查权限引擎
    async fn gate_calls<'a>(
        &self,
        tool_calls: &'a [PendingToolCall],
        tool_set: &'a AgentToolSet,
        working_dir: &std::path::Path,
    ) -> (Vec<Scheduled<'a>>, Vec<Candidate<'a>>) {
        let mut scheduled = Vec::with_capacity(tool_calls.len());
        let mut candidates = Vec::with_capacity(tool_calls.len());
        let mut gate = self.permission.lock().await;
        for call in tool_calls {
            // 先救能救的（双编码、尾巴脏、空参）。救不回来的是半截 JSON，输出被截断，
            // 结果不可预期，判错回传让模型重发。此判定只此一处，上游不再预过滤
            let (mut args, mut note) = match crate::agent::tools::args::parse(&call.args_json) {
                Ok(parsed) => (
                    parsed.value,
                    merge_notes(
                        call.name_note.clone(),
                        parsed.repair.map(|repair| repair.to_string()),
                    ),
                ),
                Err(error) => {
                    let _ = self.deps.event_tx.send(AgentEvent::ToolCallBegin {
                        id: call.id.clone(),
                        name: call.name.clone(),
                        args: serde_json::Value::Null,
                    });
                    let usage = usage_hint_for(tool_set, &call.name);
                    scheduled.push(Scheduled::Invalid {
                        call,
                        message: format!(
                            "参数无效（疑似输出被截断）：{error}。请重新发起该调用\n{usage}"
                        ),
                    });
                    continue;
                }
            };
            // 参数形状归一（单数 path 变成 files 的第一项这类）：搬过就并进同一份提示
            if let Some(shape) = crate::agent::tools::args::normalize_args(&call.name, &mut args) {
                note = merge_notes(note, Some(shape));
            }

            let _ = self.deps.event_tx.send(AgentEvent::ToolCallBegin {
                id: call.id.clone(),
                name: call.name.clone(),
                args: args.clone(),
            });

            let Some(entry) = tool_set.get(&call.name) else {
                scheduled.push(Scheduled::Unknown(call));
                continue;
            };

            // 校验排在权限之前。失败回灌模型并附用法：校验不过最常见的原因就是参数形状不对
            if let Err(message) = entry.tool().validate_input(&args) {
                scheduled.push(Scheduled::Invalid {
                    call,
                    message: format!(
                        "{message}\n{}",
                        crate::agent::tools::args::usage_hint(entry.tool())
                    ),
                });
                continue;
            }

            // 能力面：文件类工具给路径，shell 类工具给命令，权限规则按它们匹配
            let paths = entry.path_targets(&args, working_dir);
            let command = entry.command_target(&args);
            let facts = ToolFacts {
                name: &call.name,
                paths: &paths,
                command: command.as_deref(),
                provider_verdict: entry.provider_verdict().cloned(),
            };
            let decision = gate.check(&facts);
            // 留痕：放行量大走 debug，拒绝与询问走 info，是事后复盘的关键节点
            match &decision {
                Decision::Allow { .. } => {
                    tracing::debug!(tool = %call.name, "permission: allow")
                }
                Decision::Deny { reason, .. } => {
                    tracing::info!(tool = %call.name, reason = ?reason, "permission: deny")
                }
                Decision::Ask { .. } => {
                    tracing::info!(tool = %call.name, "permission: ask")
                }
            }
            candidates.push(Candidate {
                ready: Ready { call, args, note },
                entry,
                decision,
            });
        }
        (scheduled, candidates)
    }

    /// 第二趟，锁外：跑 PreToolUse 钩子，把它的结论和权限引擎的判定合成一条。
    /// 询问只有一条通道，一次只等一个审批，所以在这里一次问清，执行时不再把关
    async fn apply_pre_hooks<'a>(
        &self,
        candidates: Vec<Candidate<'a>>,
        session_id: &str,
        working_dir: &std::path::Path,
        scheduled: &mut Vec<Scheduled<'a>>,
    ) {
        let hooks = self
            .deps
            .hooks
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        for Candidate {
            ready,
            entry,
            decision,
        } in candidates
        {
            // 引擎已经拒绝：钩子只能收紧，收不动一个拒绝，脚本不必再跑
            if let Decision::Deny { .. } = decision {
                scheduled.push(Scheduled::Denied {
                    call: ready.call,
                    reason: format!("Permission denied for tool: {}", ready.call.name),
                });
                continue;
            }
            // 脚本做实质检查（拦命令、审参数）要看得见上下文
            let payload = serde_json::json!({
                "event": "pre_tool_use",
                "session_id": session_id,
                "cwd": working_dir.to_string_lossy(),
                "tool": &ready.call.name,
                "tool_input": &ready.args,
            });
            let pre = hooks
                .run(
                    crate::agent::hooks::HookEvent::PreToolUse,
                    Some(&ready.call.name),
                    &payload,
                )
                .await;
            // Pre 的 additionalContext 暂无附着点，结果还没产生。留痕，不静默
            if let Some(context) = &pre.additional_context {
                tracing::debug!(tool = %ready.call.name, context = %context, "PreToolUse additionalContext（暂无回灌通道）");
            }
            // 钩子要问就转成一次真实询问，问的也只是「这次调用能不能跑」。引擎已经在
            // 问时保留引擎那份：它带着命中的规则，理由更完整，不叠第二问
            let decision = match pre.decision {
                crate::agent::hooks::HookDecision::Block(message) => {
                    scheduled.push(Scheduled::Denied {
                        call: ready.call,
                        reason: format!("blocked by PreToolUse hook: {message}"),
                    });
                    continue;
                }
                crate::agent::hooks::HookDecision::Ask(message) => match decision {
                    Decision::Ask { .. } => decision,
                    _ => hook_ask(&ready.call.name, message),
                },
                crate::agent::hooks::HookDecision::Pass => decision,
            };
            match decision {
                Decision::Allow { .. } => {
                    let concurrency_safe = entry.tool().is_concurrency_safe(&ready.args);
                    scheduled.push(Scheduled::Auto {
                        ready,
                        concurrency_safe,
                    });
                }
                // 只剩 Ask：Deny 在上面已经出局
                _ => scheduled.push(Scheduled::Ask { ready, decision }),
            }
        }
    }

    /// 照着判定执行。结果按完成先后收齐，调用方负责排回原始顺序
    async fn run_scheduled(
        &self,
        scheduled: &[Scheduled<'_>],
        tool_calls: &[PendingToolCall],
        tool_set: &AgentToolSet,
        working_dir: &std::path::Path,
        session_id: &str,
    ) -> Vec<ToolCallOutcome> {
        let mut results = self
            .run_auto(scheduled, tool_set, working_dir, session_id)
            .await;
        results.extend(refused_outcomes(scheduled, tool_set));
        self.run_asking(scheduled, tool_set, working_dir, session_id, &mut results)
            .await;
        fill_cancelled(tool_calls, &mut results);
        results
    }

    /// 能直接执行的调用：连续的「可以和别人同时跑」并成一批并发，其余各自串行。
    /// 取消到达时收下已就绪的结果，未完成的不再等，剩下的由收尾补「已取消」
    async fn run_auto(
        &self,
        scheduled: &[Scheduled<'_>],
        tool_set: &AgentToolSet,
        working_dir: &std::path::Path,
        session_id: &str,
    ) -> Vec<ToolCallOutcome> {
        let auto: Vec<(&Ready<'_>, bool)> = scheduled
            .iter()
            .filter_map(|item| match item {
                Scheduled::Auto {
                    ready,
                    concurrency_safe,
                } => Some((ready, *concurrency_safe)),
                _ => None,
            })
            .collect();
        let mut results = Vec::new();
        let mut rest = auto.as_slice();
        while let [(ready, concurrency_safe), tail @ ..] = rest {
            if !*concurrency_safe {
                // 写类工具串行，避免互相踩；取消后不再启动新的
                if self.cancel.is_cancelled() {
                    break;
                }
                results.push(
                    self.execute_ready(ready, tool_set, working_dir, session_id)
                        .await,
                );
                rest = tail;
                continue;
            }
            let batch_end = tail
                .iter()
                .position(|(_, safe)| !safe)
                .unwrap_or(tail.len());
            let (batch, remaining) = rest.split_at(batch_end + 1);
            rest = remaining;
            let futs: Vec<_> = batch
                .iter()
                .map(|(ready, _)| self.execute_ready(ready, tool_set, working_dir, session_id))
                .collect();
            // 并发批与取消赛跑。MCP 与网络类工具自己不看取消，这是它们唯一的可中断出口。
            // buffer_unordered 保持既有的并发上限
            let mut stream = futures::stream::iter(futs).buffer_unordered(MAX_TOOL_CONCURRENCY);
            let cancelled = loop {
                tokio::select! {
                    biased;
                    _ = self.cancel.cancelled() => break true,
                    outcome = stream.next() => match outcome {
                        Some(outcome) => results.push(outcome),
                        None => break false,
                    },
                }
            };
            if cancelled {
                // 收下已就绪的结果，不阻塞；未完成的随流丢弃，IO 中的 future 放开即释放
                while let Some(Some(outcome)) = stream.next().now_or_never() {
                    results.push(outcome);
                }
                break;
            }
        }
        results
    }

    /// 要用户点头的调用依次问、依次执行。取消后剩下的不再等人，由收尾补「已取消」
    async fn run_asking(
        &self,
        scheduled: &[Scheduled<'_>],
        tool_set: &AgentToolSet,
        working_dir: &std::path::Path,
        session_id: &str,
        results: &mut Vec<ToolCallOutcome>,
    ) {
        for item in scheduled {
            if self.cancel.is_cancelled() {
                break;
            }
            if let Scheduled::Ask { ready, decision } = item {
                results.push(
                    self.handle_ask_permission(ready, decision, tool_set, working_dir, session_id)
                        .await,
                );
            }
        }
    }

    /// 执行一次过了判定的调用：计时与收口日志在这里，本体在 execute_single_tool_inner
    async fn execute_ready(
        &self,
        ready: &Ready<'_>,
        tool_set: &AgentToolSet,
        working_dir: &std::path::Path,
        session_id: &str,
    ) -> ToolCallOutcome {
        let started = std::time::Instant::now();
        let mut outcome = self
            .execute_single_tool_inner(
                ready.call.id.clone(),
                ready.call.name.clone(),
                ready.args.clone(),
                working_dir,
                session_id,
                tool_set,
            )
            .await;
        // 调用被自动纠正过（名字别名、参数修复、形状归一）而执行照常成功：结果尾部附
        // 说明与正确用法，模型下一轮自己改对，而不是每轮都靠兼容层兜底
        if let (Some(note), Some(entry)) = (ready.note.as_deref(), tool_set.get(&ready.call.name)) {
            outcome.result.content.push_str(&format!(
                "\n\n[hint] 调用已被自动纠正（{note}），本次调用已按纠正后的形式执行。{}",
                crate::agent::tools::args::usage_hint(entry.tool())
            ));
        }
        // 每次调用一条结构化记录：名称、耗时、成败、字节数
        tracing::info!(
            tool = %ready.call.name,
            elapsed_ms = started.elapsed().as_millis() as u64,
            is_error = outcome.result.is_error(),
            bytes = outcome.result.content.len(),
            "tool call"
        );
        outcome
    }

    /// 执行单个工具调用本体（含 PostToolUse hook、超大输出落盘、界面摘要）。
    /// PreToolUse 把关在调度阶段已经做完。
    async fn execute_single_tool_inner(
        &self,
        id: String,
        name: String,
        args: serde_json::Value,
        working_dir: &std::path::Path,
        session_id: &str,
        tool_set: &AgentToolSet,
    ) -> ToolCallOutcome {
        // hook 集合热重载：调用前克隆当前快照。clone-on-read 是有意设计——
        // 收尾的 Post 判定用同一份 hook 集合（中途 reload 不影响进行中的工具），
        // 且 std RwLock guard 不能跨 await
        let hooks = self
            .deps
            .hooks
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let entry: Option<&ToolEntry> = tool_set.get(&name);
        let ctx = self
            .build_tool_context(working_dir, session_id, id.clone(), tool_set)
            .await;
        let mut result = self
            .run_tool_body(entry, &name, args.clone(), &ctx, tool_set)
            .await;
        // 收尾（Post hook 回灌 + 超限落盘）与执行走同一份实现：
        // 审批后执行的那条路径此前绕过了它，hook 拦不住、大结果也不落盘
        result = self
            .finish_tool_result(entry, &name, &args, session_id, working_dir, &hooks, result)
            .await;
        // 界面摘要：工具自己说这一次干了什么（无工具可用时退化为内容截断）
        let summary = match &entry {
            Some(e) => e.tool().summary(&args, &result),
            None => plain_summary(&result),
        };
        ToolCallOutcome {
            id,
            result,
            summary,
        }
    }

    /// 工具本体执行（Auto 批与 Approve 后两条路径共用）。
    /// panic 隔离在这一次做：单个工具 panic 不该拖垮整批与循环，
    /// 转成普通错误结果——配对、连续失败计数与界面展示全部照常
    async fn run_tool_body(
        &self,
        entry: Option<&ToolEntry>,
        name: &str,
        args: serde_json::Value,
        ctx: &ToolContext,
        tool_set: &AgentToolSet,
    ) -> ToolResult {
        match entry {
            Some(e) => {
                if let Some(source) = &e.source {
                    ctx.resources
                        .plugin_host
                        .ensure_running(&wem_protocol::plugin::PluginId::from_key(source.as_str()));
                }
                match futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(
                    e.tool().execute(args, ctx),
                ))
                .await
                {
                    Ok(r) => r,
                    Err(payload) => {
                        let reason = super::loop_runner::panic_message(&payload);
                        tracing::error!(tool = %name, reason = %reason, "tool panicked");
                        ToolResult::error(format!(
                            "Tool '{}' panicked internally: {}",
                            name, reason
                        ))
                    }
                }
            }
            None => ToolResult::error(format!(
                "Unknown tool: {name}{}",
                tool_hint(name, &available_tools(tool_set)).unwrap_or_default()
            )),
        }
    }

    /// 工具结果收尾（两条路径共用）：PostToolUse hook 回灌 + 超大输出落盘。
    /// 落盘必须在 hook 之后——否则 hook 追加的检查输出不会进 artifact
    // 执行上下文显式传递（session / 目录 / hook 引擎各是一件事），
    // 打包成结构体只是把同一串参数挪个位置；真实入参就是这么多
    #[allow(clippy::too_many_arguments)]
    async fn finish_tool_result(
        &self,
        entry: Option<&ToolEntry>,
        name: &str,
        args: &serde_json::Value,
        session_id: &str,
        working_dir: &std::path::Path,
        hooks: &crate::agent::hooks::HookEngine,
        mut result: ToolResult,
    ) -> ToolResult {
        // 输出带尾部截断（全文可能上 MB，hook 只要判断结果）
        let output_tail = {
            let cap = result
                .content
                .floor_char_boundary(result.content.len().min(2_000));
            result.content[..cap].to_string()
        };
        let post_payload = serde_json::json!({
            "event": "post_tool_use",
            "session_id": session_id,
            "cwd": working_dir.to_string_lossy(),
            "tool": name,
            "tool_input": args,
            "tool_result": output_tail,
            "is_error": result.is_error(),
        });
        let post = hooks
            .run(
                crate::agent::hooks::HookEvent::PostToolUse,
                Some(name),
                &post_payload,
            )
            .await;
        // 「改完自动检查」：hook 的输出作为附加内容回灌模型——
        // 检查失败的输出出现在该工具的结果里，模型下一轮据此修正
        if let Some(output) = post.output {
            result.content.push_str("\n\n[hook output]\n");
            result.content.push_str(&output);
        }
        if let Some(context) = post.additional_context {
            result.content.push_str("\n\n[hook context]\n");
            result.content.push_str(&context);
        }
        if let Some(limit) = entry
            .as_ref()
            .and_then(|entry| entry.tool().result_spill_limit_chars())
        {
            let limit = limit.min(DEFAULT_RESULT_SPILL_LIMIT_CHARS);
            if result.content.chars().count() > limit {
                result.spill(session_id).await;
            }
        }
        result
    }

    /// 处理要用户点头的调用：等审批、落规则、执行
    async fn handle_ask_permission(
        &self,
        ready: &Ready<'_>,
        decision: &Decision,
        tool_set: &AgentToolSet,
        working_dir: &std::path::Path,
        session_id: &str,
    ) -> ToolCallOutcome {
        // 从 Ask 决策取出说明、原因与建议，随事件广播给客户端呈现
        let (message, reason, suggestions) = match decision {
            Decision::Ask {
                message,
                reason,
                suggestions,
            } => (message.clone(), reason.clone(), suggestions.clone()),
            // 不是 Ask 的调用不该走到这里
            _ => ("需要确认".to_string(), DecisionReason::Default, Vec::new()),
        };

        let approval_id = uuid::Uuid::new_v4().simple().to_string();
        let (approval_tx, approval_rx) = tokio::sync::oneshot::channel::<ApprovalDecision>();
        {
            let mut runtime = self.runtime.lock().await;
            if runtime.pending_interaction.is_some() {
                return ToolCallOutcome {
                    id: ready.call.id.clone(),
                    result: ToolResult::error("Another tool approval is already pending"),
                    summary: format!("{} 审批冲突（已有挂起审批）", ready.call.name),
                };
            }
            runtime.pending_interaction = Some(PendingInteraction::Approval(PendingApproval {
                approval_id: approval_id.clone(),
                tool_name: ready.call.name.clone(),
                args: ready.args.clone(),
                message: message.clone(),
                reason: reason.clone(),
                suggestions: suggestions.clone(),
                tx: approval_tx,
            }));
            runtime.set_state(AgentRunState::WaitingForUser);
        }

        let _ = self.deps.event_tx.send(AgentEvent::PermissionRequired {
            approval_id,
            tool_name: ready.call.name.clone(),
            args: ready.args.clone(),
            message,
            reason,
            suggestions,
        });

        // 等用户点头。取消、超时、通道关闭一律当作拒绝
        let approval: ApprovalDecision = tokio::select! {
            _ = self.cancel.cancelled() => ApprovalDecision::Deny,
            received = tokio::time::timeout(Duration::from_secs(120), approval_rx) => match received {
                Ok(Ok(decision)) => decision,
                _ => ApprovalDecision::Deny,
            },
        };

        {
            let mut runtime = self.runtime.lock().await;
            runtime.pending_interaction = None;
            if runtime.state == AgentRunState::WaitingForUser {
                runtime.set_state(AgentRunState::Running);
            }
        }

        // 落规则：AllowAlways 与 DenyAlways 生效，AllowOnce 与 Deny 没有副作用
        self.permission.lock().await.apply_approval(&approval);

        let allowed = matches!(
            approval,
            ApprovalDecision::AllowOnce | ApprovalDecision::AllowAlways { .. }
        );
        if !allowed {
            return ToolCallOutcome {
                id: ready.call.id.clone(),
                result: ToolResult::denied(format!(
                    "Permission denied for tool: {}",
                    ready.call.name
                )),
                summary: format!("工具 {} 被用户拒绝", ready.call.name),
            };
        }

        let entry = tool_set.get(&ready.call.name);
        let ctx = self
            .build_tool_context(working_dir, session_id, ready.call.id.clone(), tool_set)
            .await;
        // 与直接执行的路径共用同一份执行与收尾：审批放行不等于可以绕过 hook、落盘与
        // panic 隔离，那三件正是「执行一次工具」的固有部分
        let hooks = self
            .deps
            .hooks
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut result = self
            .run_tool_body(entry, &ready.call.name, ready.args.clone(), &ctx, tool_set)
            .await;
        result = self
            .finish_tool_result(
                entry,
                &ready.call.name,
                &ready.args,
                session_id,
                working_dir,
                &hooks,
                result,
            )
            .await;
        // 同一份纪律：调用被纠正过就附正确用法
        if let (Some(note), Some(entry)) = (ready.note.as_deref(), entry) {
            result.content.push_str(&format!(
                "\n\n[hint] 调用已被自动纠正（{note}），本次调用已按纠正后的形式执行。{}",
                crate::agent::tools::args::usage_hint(entry.tool())
            ));
        }
        let summary = match entry {
            Some(entry) => entry.tool().summary(&ready.args, &result),
            None => plain_summary(&result),
        };
        ToolCallOutcome {
            id: ready.call.id.clone(),
            result,
            summary,
        }
    }

    /// 构造工具执行上下文（Auto 并发批 + Ask 审批后两条执行路径共用，消除重复构造）。
    /// context 用量从 ContextManager 快照取（单一真数）。
    async fn build_tool_context(
        &self,
        working_dir: &std::path::Path,
        session_id: &str,
        call_id: String,
        tool_set: &AgentToolSet,
    ) -> ToolContext {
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
                sources: self.deps.tools.clone(),
                history: self.deps.history.clone(),
                visible_sources: std::sync::Arc::new(tool_set.discoverable_source_ids()),
                active_sources: std::sync::Arc::new(tool_set.source_ids()),
                deferred_sources: std::sync::Arc::new(
                    tool_set.deferred_source_ids().iter().cloned().collect(),
                ),
                plugin_host: self.deps.execution.plugins.clone(),
                background: self.deps.execution.background.clone(),
                tasks: self.deps.execution.tasks.clone(),
                file_tracker: self.deps.execution.file_tracker.clone(),
                ask: std::sync::Arc::new(LoopAskSink {
                    runtime: self.runtime.clone(),
                    event_tx: self.deps.event_tx.clone(),
                    cancel: self.cancel.clone(),
                }),
                snapshot: {
                    // 快照出口：本轮首次编辑时开点、同文件只存一次——存的是
                    // 「本轮起点」的原文（撤销语义 = 退回本轮之前）。存储失败
                    // 静默放弃：快照是安全带，不能阻塞编辑本身
                    let store = crate::agent::snapshots::SnapshotStore::new(session_id);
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
                        let Some((point, seen)) = guard.as_mut() else {
                            return;
                        };
                        if !seen.insert(path.to_path_buf()) {
                            return;
                        }
                        store.save_file(point, path);
                    })
                },
            },
            progress: self.deps.event_tx.clone(),
        }
    }
}

/// AskSink 的 runtime 实现（ask_user 的等待端）：与审批
///（handle_ask_permission）同构——挂起槽 + 事件广播 + select 等待。
/// 引擎侧兜底（取消 / 窗口到点 / 通道关闭）按「放弃」返回（无安全含义，
/// 与审批的 fail-safe Deny 不同）
struct LoopAskSink {
    runtime: Arc<Mutex<crate::agent::runtime::AgentRuntime>>,
    event_tx: AgentEventStream,
    cancel: tokio_util::sync::CancellationToken,
}

/// 引擎侧放弃的回执：这些收尾都不是用户的选择，不能标成「用户作答」——
/// 模型据此保守处理，历史上也看得出「没人答」而不是「答了空」
fn dismissed_reply() -> wem_protocol::agent::event::QuestionReply {
    wem_protocol::agent::event::QuestionReply {
        answers: Vec::new(),
        resolution: wem_protocol::agent::event::QuestionResolution::Dismissed,
    }
}

#[async_trait::async_trait]
impl crate::agent::tools::AskSink for LoopAskSink {
    async fn ask(
        &self,
        questions: Vec<wem_protocol::agent::event::UserQuestion>,
        auto_resolution_ms: Option<u64>,
    ) -> wem_protocol::agent::event::QuestionReply {
        let (tx, rx) = tokio::sync::oneshot::channel::<wem_protocol::agent::event::QuestionReply>();
        {
            let mut rt = self.runtime.lock().await;
            // 已有挂起交互（审批或另一提问）不排队：按放弃返回，模型可稍后重试
            if rt.pending_interaction.is_some() {
                return dismissed_reply();
            }
            rt.pending_interaction = Some(PendingInteraction::Question(PendingQuestion {
                tx,
                questions: questions.clone(),
                auto_resolution_ms,
            }));
            rt.set_state(AgentRunState::WaitingForUser);
        }
        // auto_resolution_ms 交给客户端：非阻塞问题到点由 UI 用「推荐项 / 最佳判断」
        // 自动解决（可被用户的任何输入打断）。引擎侧只做长兜底超时
        let _ = self.event_tx.send(AgentEvent::UserQuestionRequired {
            questions,
            auto_resolution_ms,
        });

        // 10 分钟窗口（用户可能离开很久）；取消/超时/通道关闭一律按放弃
        let reply = tokio::select! {
            _ = self.cancel.cancelled() => None,
            recv = tokio::time::timeout(Duration::from_secs(600), rx) => recv.ok().and_then(|r| r.ok()),
        };
        {
            let mut rt = self.runtime.lock().await;
            rt.pending_interaction = None;
            if rt.state == AgentRunState::WaitingForUser {
                rt.set_state(AgentRunState::Running);
            }
        }
        reply.unwrap_or_else(dismissed_reply)
    }
}

// ─── hook 判定 → 权限询问 ─────────────────────────────────────

/// PreToolUse hook 的 ask 转成权限引擎的一次询问：一条审批通道、一种等待语义
///（取消 / 超时 / 无通道一律按拒绝）。决策原因用 SafetyCheck——协议里的这一格
/// 就是「一次检查要求确认」，hook 正是这个检查；不为此新增协议变体
fn hook_ask(tool_name: &str, reason: String) -> Decision {
    Decision::Ask {
        message: format!("PreToolUse hook 要求确认后再使用 {tool_name}"),
        reason: DecisionReason::SafetyCheck { reason },
        suggestions: Vec::new(),
    }
}

// ─── 未知工具名纠错 ────────────────────────────────────────────

/// 本 Step 可用的工具名：纠错建议与可用清单都从这里取
fn available_tools(tool_set: &AgentToolSet) -> Vec<&str> {
    tool_set.defs().iter().map(|d| d.name.as_str()).collect()
}

/// 拒绝回灌里的纠错提示：名字不在当前可用集合时给最近邻建议，认不出就给
/// 可用清单。名字本身可用（权限拒绝、参数校验失败）返回 None——那种场合
/// 建议只会把模型引向另一个工具。
fn tool_hint(name: &str, available: &[&str]) -> Option<String> {
    if available.contains(&name) {
        return None;
    }
    // 模型常把参数一起塞进名字（`read_file path=a.txt`）：只对首个 token 建议
    // 祈使句而不是问句：数据里「Did you mean」出现后模型仍会重复同一个
    // 错名——「改用 X」是可直接执行的动作，「你是想说 X 吗」还要它自己决策
    Some(match suggest_tool(tool_name_token(name), available) {
        Some(best) => format!(" Use '{best}' instead."),
        None => format!(" Available tools: {}", available.join(", ")),
    })
}

/// 工具名的首个 token：名字里夹带空白/参数时，只有它有意义
fn tool_name_token(name: &str) -> &str {
    name.split_whitespace().next().unwrap_or(name)
}

/// 未知工具名的最近邻建议：编辑距离不超过 3 且最短者。
/// 模型常把工具名写成短名（read 之于 read_file）——一条带建议的错误
/// 能让它下一步就自纠，否则会在后续轮次里继续猜
fn suggest_tool(name: &str, available: &[&str]) -> Option<String> {
    const MAX_DISTANCE: usize = 3;
    let mut best: Option<(&str, usize)> = None;
    for &candidate in available {
        let distance = name_distance(name, candidate);
        if distance <= MAX_DISTANCE
            && best.is_none_or(|(_, best_distance)| distance < best_distance)
        {
            best = Some((candidate, distance));
        }
    }
    best.map(|(candidate, _)| candidate.to_string())
}

/// 名字距离：后缀命中按 1 计——模型常省略前缀（read 之于 read_file 的
/// 编辑距离是 5，纯编辑距离会把它排到 grep 后面）；同族按 2 计——首个下划线
/// 之前的段相同就是同一个工具族的动作名（shell_command 之于 shell_exec 的
/// 编辑距离是 7，纯编辑距离会把它们判成毫不相干）
fn name_distance(name: &str, candidate: &str) -> usize {
    if candidate == name {
        return 0;
    }
    if candidate.ends_with(name) || name.ends_with(candidate) {
        return 1;
    }
    // 同一组词换个顺序（read_file ↔ read_file）：纯编辑距离是 9，会把最像的
    // 候选直接排除；按「下划线分词后集合相等」判，这种错法一次就能纠回来
    if same_words_in_any_order(name, candidate) {
        return 1;
    }
    if tool_family(name) == tool_family(candidate) {
        return 2;
    }
    edit_distance(name, candidate)
}

/// 下划线分词后两组词是否相同（顺序无关）：read_file 与 read_file 是同一组词。
/// 要求词数 > 1——单词名靠编辑距离就够了，不必另开一条规则
fn same_words_in_any_order(a: &str, b: &str) -> bool {
    let mut left: Vec<&str> = a.split('_').filter(|w| !w.is_empty()).collect();
    let mut right: Vec<&str> = b.split('_').filter(|w| !w.is_empty()).collect();
    if left.len() < 2 || left.len() != right.len() {
        return false;
    }
    left.sort_unstable();
    right.sort_unstable();
    left == right
}

/// 工具族名：首个下划线之前那段（shell_exec / shell_command 都属 shell）
fn tool_family(name: &str) -> &str {
    name.split('_').next().unwrap_or(name)
}

/// 编辑距离（按字符，不是字节：中文工具名也不会算错）
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let substitution = prev[j] + usize::from(ca != cb);
            cur[j + 1] = substitution.min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 短名 → 最近的完整名；差太远的名字不瞎猜
    #[test]
    fn suggest_tool_picks_nearest_name() {
        let available = ["read_file", "write_file", "shell_exec", "grep"];
        assert_eq!(
            suggest_tool("read", &available).as_deref(),
            Some("read_file")
        );
        assert_eq!(
            suggest_tool("write", &available).as_deref(),
            Some("write_file")
        );
        assert_eq!(suggest_tool("zzzzzz", &available), None);
    }

    #[test]
    fn edit_distance_counts_chars() {
        assert_eq!(edit_distance("read", "read"), 0);
        assert_eq!(edit_distance("read", "red"), 1);
        assert_eq!(edit_distance("", "abc"), 3);
        // 中文按字符算（不是字节）
        assert_eq!(edit_distance("读文件", "读文件"), 0);
    }

    /// 不在可用集合的名字：近似名给建议，认不出的给可用清单（拒绝回灌的
    /// 每一档都走同一个 tool_hint，不留「只有 Blocked 有建议」的口子）
    #[test]
    fn unknown_tool_names_get_a_suggestion_or_the_available_list() {
        let available = ["read_file", "write_file", "shell_exec", "grep"];
        assert_eq!(
            tool_hint("read", &available).as_deref(),
            Some(" Use \'read_file\' instead.")
        );
        let unknown = tool_hint("zzzzzz", &available).expect("认不出也要给可用清单");
        assert!(unknown.contains("Available tools:"), "{unknown}");
        for name in available {
            assert!(unknown.contains(name), "清单要列全 {name}: {unknown}");
        }
    }

    /// 同族名也要认得出：shell_command 与 shell_exec 的编辑距离是 7，
    /// 纯编辑距离会把它判成「完全不相干」，只能给一屏可用清单
    #[test]
    fn family_names_are_suggested() {
        let available = ["read_file", "write_file", "shell_exec", "grep"];
        assert_eq!(
            tool_hint("shell_command", &available).as_deref(),
            Some(" Use \'shell_exec\' instead.")
        );
    }

    /// 词序颠倒（read_file ↔ read_file）：编辑距离是 9，纯距离会判成不相干，
    /// 于是只给一屏可用清单——模型下一轮往往继续用同一个错名
    #[test]
    fn reordered_words_are_suggested() {
        let available = [
            "read_file",
            "write_file",
            "shell_exec",
            "grep",
            "apply_patch",
        ];
        assert_eq!(
            tool_hint("file_read", &available).as_deref(),
            Some(" Use \'read_file\' instead.")
        );
        assert_eq!(
            tool_hint("file_write", &available).as_deref(),
            Some(" Use \'write_file\' instead.")
        );
    }

    /// 名字里夹带参数（`read_file path=a.txt`）时按首个 token 建议；
    /// 名字本身可用的不给建议
    #[test]
    fn tool_name_with_arguments_is_advised_by_its_first_token() {
        let available = ["read_file", "write_file", "shell_exec", "grep"];
        assert_eq!(
            tool_hint("read_file path=a.txt", &available).as_deref(),
            Some(" Use \'read_file\' instead."),
            "参数写进名字也认得出是同一个工具"
        );
        assert_eq!(
            tool_hint("read path=a.txt", &available),
            tool_hint("read", &available),
            "首个 token 之外的部分不影响建议"
        );
        assert_eq!(
            tool_hint("read_file", &available),
            None,
            "名字可用：权限拒绝/参数无效不是名字写错，不给建议"
        );
    }
}
