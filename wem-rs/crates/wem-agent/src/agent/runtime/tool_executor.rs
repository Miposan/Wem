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
use super::stream::AgentEventStream;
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

impl AgentLoop {
    /// 执行工具调用（含权限检查、并发分批、审批）。
    /// 工具集合来自本 Step 的上下文快照；工作目录仍从 runtime 现取。
    pub(crate) async fn execute_tools(
        &self,
        tool_calls: &[PendingToolCall],
        session_id: &str,
        tool_set: &AgentToolSet,
    ) -> Vec<ToolCallOutcome> {
        let working_dir = self.runtime.lock().await.config.working_dir.clone();
        let working_dir = working_dir.as_path();

        // Phase 1: 参数解析 + 语义校验 + 权限判定 + PreToolUse hook（串行，按模型
        // 给出的顺序——判定顺序测试的依据）。
        //
        // 「这次调用能不能跑」只在这里出结论：权限引擎的判定与 PreToolUse hook 的
        // 把关合成一条（hook 只能收紧）。执行阶段不再问第二遍——审批放行后执行的
        // 那条路径因此也逃不过 hook
        enum Scheduled<'a> {
            // Auto(tc, args, concurrency_safe, repair)：可执行，cs 决定并入并发
            // 批还是串行；repair = 参数被自动纠正的说明（None = 原样合法）
            Auto(&'a PendingToolCall, serde_json::Value, bool, Option<String>),
            Ask(
                &'a PendingToolCall,
                serde_json::Value,
                Decision,
                Option<String>,
            ),
            // 拒绝 + 回灌模型的那句话（引擎的 deny 与 hook 的 block 各有各的说法）
            Denied(&'a PendingToolCall, String),
            Blocked(&'a PendingToolCall),
            Invalid(&'a PendingToolCall, String), // args 解析 / 校验失败，错误回灌模型
        }

        let mut scheduled = Vec::with_capacity(tool_calls.len());
        // 过了参数关、等下一步判定的调用。判定与 hook 分两趟：判定要拿 gate 锁
        //（同步、快），hook 要跑子进程（可能挂 10 秒）——锁内不跑子进程，否则
        // 一条慢脚本会让整个会话的权限引擎一起等
        let mut candidates: Vec<(
            &PendingToolCall,
            &ToolEntry,
            serde_json::Value,
            Option<String>,
            Decision,
        )> = Vec::with_capacity(tool_calls.len());
        {
            let mut gate = self.permission.lock().await;
            for tc in tool_calls {
                // args 解析：先鲁棒修复（双编码 / 尾巴脏 / 空参），能救就救；
                // 救不回来 = 半截 JSON（输出被 token 上限截断），执行结果不可
                // 预期，判错（Fault）回传让模型重发。此判定只此一处，上游
                // 不再预过滤；修复过的调用执行完附正确用法提示（见 usage_hint）
                let (mut args_val, mut note) = match crate::agent::tools::args::parse(&tc.args_json)
                {
                    Ok(parsed) => {
                        // 名字兼容层的说明（入口映射过）与参数修复说明合流：
                        // 一份提示说清「哪里没写对」，模型下一轮同时改名字与参数
                        let mut note = tc.name_note.clone();
                        if let Some(repair) = parsed.repair {
                            note = Some(match note {
                                Some(existing) => format!("{existing}；{repair}"),
                                None => repair.to_string(),
                            });
                        }
                        (parsed.value, note)
                    }
                    Err(error) => {
                        let _ = self.deps.event_tx.send(AgentEvent::ToolCallBegin {
                            id: tc.id.clone(),
                            name: tc.name.clone(),
                            args: serde_json::Value::Null,
                        });
                        let usage = tool_set
                            .get(&tc.name)
                            .map(|entry| crate::agent::tools::args::usage_hint(entry.tool()))
                            .unwrap_or_default();
                        scheduled.push(Scheduled::Invalid(
                            tc,
                            format!(
                                "参数无效（疑似输出被截断）：{error}。请重新发起该调用\n{usage}"
                            ),
                        ));
                        continue;
                    }
                };
                // 参数形状归一（单数 path → files[0] 等）：搬过就并进同一份提示
                if let Some(shape) =
                    crate::agent::tools::args::normalize_args(&tc.name, &mut args_val)
                {
                    note = Some(match note {
                        Some(existing) => format!("{existing}；{shape}"),
                        None => shape,
                    });
                }

                let _ = self.deps.event_tx.send(AgentEvent::ToolCallBegin {
                    id: tc.id.clone(),
                    name: tc.name.clone(),
                    args: args_val.clone(),
                });

                let Some(entry) = tool_set.get(&tc.name) else {
                    scheduled.push(Scheduled::Blocked(tc));
                    continue;
                };

                // validate_input（独立阶段，权限之前；失败回灌模型 + 用法提示——
                // 校验失败最常见的根因就是参数形状不对）
                if let Err(msg) = entry.tool().validate_input(&args_val) {
                    scheduled.push(Scheduled::Invalid(
                        tc,
                        format!(
                            "{msg}\n{}",
                            crate::agent::tools::args::usage_hint(entry.tool())
                        ),
                    ));
                    continue;
                }
                // 能力面提取：路径（FsTool）+ 命令/自检（ShellTool）
                let paths = entry.path_targets(&args_val, working_dir);
                let command = entry.command_target(&args_val);
                let facts = ToolFacts {
                    name: &tc.name,
                    paths: &paths,
                    command: command.as_deref(),
                    provider_verdict: entry.provider_verdict().cloned(),
                };
                let decision = gate.check(&facts);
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
                candidates.push((tc, entry, args_val, note, decision));
            }
        }

        // PreToolUse hook：在这里与权限判定合成一条结论，而不是留在执行里。
        // 询问只有一条通道（一次只在等一个审批），并发批里的几次询问会互相顶掉；
        // 执行阶段也不再重复把关——「能不能跑」只有一个判定点
        let hooks = self
            .deps
            .hooks
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        for (tc, entry, args_val, note, decision) in candidates {
            // 引擎已经拒绝：hook 只能收紧，收不动一个拒绝——脚本不必再跑
            if let Decision::Deny { .. } = decision {
                scheduled.push(Scheduled::Denied(
                    tc,
                    format!("Permission denied for tool: {}", tc.name),
                ));
                continue;
            }
            // payload 扩全（hook 协议 2026-10-02）：event / session_id / cwd /
            // tool / tool_input——脚本做实质检查（拦命令、审参数）要看得见上下文
            let payload = serde_json::json!({
                "event": "pre_tool_use",
                "session_id": session_id,
                "cwd": working_dir.to_string_lossy(),
                "tool": &tc.name,
                "tool_input": &args_val,
            });
            let pre = hooks
                .run(
                    crate::agent::hooks::HookEvent::PreToolUse,
                    Some(&tc.name),
                    &payload,
                )
                .await;
            // Pre 的 additionalContext 暂无附着点（结果还没产生）——留痕不静默
            if let Some(ctx) = &pre.additional_context {
                tracing::debug!(tool = %tc.name, context = %ctx, "PreToolUse additionalContext（暂无回灌通道）");
            }
            // hook 的 ask 转成一次真实询问：审批通道只有一条，问题也只有一个
            //（这次调用能不能跑）。引擎已经在问时保留引擎那份——它带着命中规则
            // 等更完整的理由，不叠第二问
            let decision = match pre.decision {
                crate::agent::hooks::HookDecision::Block(msg) => {
                    scheduled.push(Scheduled::Denied(
                        tc,
                        format!("blocked by PreToolUse hook: {msg}"),
                    ));
                    continue;
                }
                crate::agent::hooks::HookDecision::Ask(msg) => match decision {
                    Decision::Ask { .. } => decision,
                    _ => hook_ask(&tc.name, msg),
                },
                crate::agent::hooks::HookDecision::Pass => decision,
            };
            match decision {
                Decision::Allow { .. } => {
                    let cs = entry.tool().is_concurrency_safe(&args_val);
                    scheduled.push(Scheduled::Auto(tc, args_val, cs, note));
                }
                // 只剩 Ask（Deny 在上面已经出局）
                _ => scheduled.push(Scheduled::Ask(tc, args_val, decision, note)),
            }
        }

        let mut results: Vec<ToolCallOutcome> = Vec::new();

        // Phase 2a: Auto 工具按 is_concurrency_safe 分批
        //   连续 concurrency_safe 的并入并发批（buffer_unordered 限并发），
        //   否则各自串行（写类不并行，避免竞争）
        let auto: Vec<(&PendingToolCall, &serde_json::Value, bool, Option<String>)> = scheduled
            .iter()
            .filter_map(|s| match s {
                Scheduled::Auto(tc, args, cs, note) => Some((*tc, args, *cs, note.clone())),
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
                    .map(|(tc, args, _, note)| {
                        self.execute_single_tool(
                            tc.id.clone(),
                            tc.name.clone(),
                            (*args).clone(),
                            note.clone(),
                            working_dir,
                            session_id,
                            tool_set,
                        )
                    })
                    .collect();
                let mut stream = futures::stream::iter(futs).buffer_unordered(MAX_TOOL_CONCURRENCY);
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
                let (tc, args, _, note) = &auto[i];
                let r = self
                    .execute_single_tool(
                        tc.id.clone(),
                        tc.name.clone(),
                        (*args).clone(),
                        note.clone(),
                        working_dir,
                        session_id,
                        tool_set,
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
                    // 名字写错是模型侧的常见失误（read / read_file 这类近似名）。
                    // 给一条最近邻建议，让模型下一步就能自纠，而不是继续猜
                    let hint = tool_hint(&tc.name, &available_tools(tool_set)).unwrap_or_default();
                    results.push(ToolCallOutcome {
                        id: tc.id.clone(),
                        // 措辞必须说「这个工具不存在」：说成「当前步骤不可用」会
                        // 让模型以为换个时机就能用，于是反复重试同一个错名
                        result: ToolResult::denied(format!(
                            "Unknown tool '{}' for this agent.{hint}",
                            tc.name,
                        )),
                        summary: format!("工具 {} 不在当前 Agent 可用集合", tc.name),
                    });
                }
                Scheduled::Denied(tc, reason) => {
                    // 能走到权限拒绝的工具名必然在集合里，tool_hint 因此恒为空；
                    // 过一遍是为了「任何拒绝回灌都带纠错」不靠调用点自觉
                    let hint = tool_hint(&tc.name, &available_tools(tool_set)).unwrap_or_default();
                    results.push(ToolCallOutcome {
                        id: tc.id.clone(),
                        // 理由由判定点写好：权限规则拒绝 / hook 阻止各有各的说法
                        result: ToolResult::denied(format!("{reason}{hint}")),
                        summary: format!("工具 {} 被拒绝", tc.name),
                    });
                }
                Scheduled::Invalid(tc, msg) => {
                    // args 解析失败时名字也可能是错的（`read_file path=a.txt`
                    // 这种把参数写进名字的调用）：同样补建议
                    let hint = tool_hint(&tc.name, &available_tools(tool_set)).unwrap_or_default();
                    results.push(ToolCallOutcome {
                        id: tc.id.clone(),
                        result: ToolResult::error(format!("{msg}{hint}")),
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
            if let Scheduled::Ask(tc, args_val, decision, note) = s {
                let result = self
                    .handle_ask_permission(
                        tc,
                        args_val,
                        note.clone(),
                        working_dir,
                        session_id,
                        tool_set,
                        decision.clone(),
                    )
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
    #[allow(clippy::too_many_arguments)]
    async fn execute_single_tool(
        &self,
        id: String,
        name: String,
        args: serde_json::Value,
        note: Option<String>,
        working_dir: &std::path::Path,
        session_id: &str,
        tool_set: &AgentToolSet,
    ) -> ToolCallOutcome {
        let started = std::time::Instant::now();
        let mut outcome = self
            .execute_single_tool_inner(id, name.clone(), args, working_dir, session_id, tool_set)
            .await;
        // 调用被自动纠正（名字别名 / 参数修复 / 形状归一）、执行照常成功：
        // 结果尾部附说明 + 正确用法，模型下一轮自己改对，而不是每轮都靠
        // 兼容层兜底
        if let (Some(note), Some(entry)) = (note, tool_set.get(&name)) {
            outcome.result.content.push_str(&format!(
                "\n\n[hint] 调用已被自动纠正（{note}），本次调用已按纠正后的形式执行。{}",
                crate::agent::tools::args::usage_hint(entry.tool())
            ));
        }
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

    /// 执行单个工具调用本体（含 PostToolUse hook、超大输出落盘、界面摘要）。
    /// PreToolUse 把关在调度阶段（execute_tools 的 Phase 1）已经做完。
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

    /// 处理 Ask 权限的工具调用（审批 UI 等待 → 落规则 → 执行）。
    #[allow(clippy::too_many_arguments)]
    async fn handle_ask_permission(
        &self,
        tc: &PendingToolCall,
        args_val: &serde_json::Value,
        note: Option<String>,
        working_dir: &std::path::Path,
        session_id: &str,
        tool_set: &AgentToolSet,
        decision: Decision,
    ) -> ToolCallOutcome {
        // 从 Ask 决策提取说明/原因/建议，随事件广播给前端/CLI 呈现
        let (message, reason, suggestions) = match &decision {
            Decision::Ask {
                message,
                reason,
                suggestions,
            } => (message.clone(), reason.clone(), suggestions.clone()),
            // 非 Ask 决策不应进入此函数，兜底
            _ => ("需要确认".to_string(), DecisionReason::Default, Vec::new()),
        };

        let approval_id = uuid::Uuid::new_v4().simple().to_string();
        let (approval_tx, approval_rx) = tokio::sync::oneshot::channel::<ApprovalDecision>();
        {
            let mut rt = self.runtime.lock().await;
            if rt.pending_interaction.is_some() {
                return ToolCallOutcome {
                    id: tc.id.clone(),
                    result: ToolResult::error("Another tool approval is already pending"),
                    summary: format!("{} 审批冲突（已有挂起审批）", tc.name),
                };
            }
            rt.pending_interaction = Some(PendingInteraction::Approval(PendingApproval {
                approval_id: approval_id.clone(),
                tool_name: tc.name.clone(),
                args: args_val.clone(),
                message: message.clone(),
                reason: reason.clone(),
                suggestions: suggestions.clone(),
                tx: approval_tx,
            }));
            rt.set_state(AgentRunState::WaitingForUser);
        }

        let _ = self.deps.event_tx.send(AgentEvent::PermissionRequired {
            approval_id,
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
            rt.pending_interaction = None;
            if rt.state == AgentRunState::WaitingForUser {
                rt.set_state(AgentRunState::Running);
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

        let entry = tool_set.get(&tc.name);
        let ctx = self
            .build_tool_context(working_dir, session_id, tc.id.clone(), tool_set)
            .await;
        // 与 Auto 路径同一份执行与收尾：审批放行不等于可以绕过 hook、落盘与
        // panic 隔离——那三件正是「执行一次工具」的固有部分
        let hooks = self
            .deps
            .hooks
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut result = self
            .run_tool_body(entry, &tc.name, args_val.clone(), &ctx, tool_set)
            .await;
        result = self
            .finish_tool_result(
                entry,
                &tc.name,
                args_val,
                session_id,
                working_dir,
                &hooks,
                result,
            )
            .await;
        // 与 Auto 路径同一纪律：调用被纠正过就附正确用法
        if let (Some(note), Some(entry)) = (note, entry) {
            result.content.push_str(&format!(
                "\n\n[hint] 调用已被自动纠正（{note}），本次调用已按纠正后的形式执行。{}",
                crate::agent::tools::args::usage_hint(entry.tool())
            ));
        }
        let summary = match &entry {
            Some(e) => e.tool().summary(args_val, &result),
            None => plain_summary(&result),
        };
        ToolCallOutcome {
            id: tc.id.clone(),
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
