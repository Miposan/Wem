//! 工具执行门 — 一次工具调用的唯一入口
//!
//! ToolGate 是 ToolRunner 的实现：循环只经 trait 交一批调用、拿回每条一个结果，
//! 认识 AgentToolSet / Clearance / ToolContext / PermissionEngine 的只有这里。
//! 它是轮级对象——取消令牌与编辑快照点一轮一份，由起循环的地方按轮构造。
//!
//! 一次调用固定走四步，入口只有 ToolRunner::run 一个：
//!
//! 1 判定 — judge_calls + apply_pre_hooks：参数解析与语义校验 → 抽能力事实
//!   （文件路径 / 命令）→ PermissionEngine 判决 → 并入 PreToolUse 钩子的结论。
//!   放行时由权限引擎签发 Clearance（放行凭据）。
//! 2 调度 — run_parallel + run_asking：一批调用全部进并行池（上限
//!   MAX_TOOL_CONCURRENCY），只有同批内声明同一路径的那些按声明顺序串行；
//!   要用户点头的走审批通道（窗口 120s，取消 / 超时 / 断线一律按拒绝）。
//! 3 执行 — run_cleared：唯一调用工具本体的地方——panic 隔离、PostToolUse 钩子、
//!   超大结果落盘、界面摘要都在这里收口。
//! 4 审计 — record_audits：每个调用一条结构化日志（工具、来源 agent、放没放行、
//!   耗时、本次声明触碰的路径与命令）。落点是日志而不是事件流：客户端界面不需要
//!   它，线上形状因此不动。
//!
//! 不变量：执行必须先拿到 Clearance。它是执行上下文（ToolContext）的构造前提，
//! 而 Clearance 的构造函数只在权限域里可见——绕过本模块跑工具，编译不过。
//! 工具本体（Tool trait）只在 crate 内可见：crate 外拿到的只是注册表与规格，
//! 连调 execute 的名字都没有；crate 内靠 Clearance 兜。行为面由 tests 的
//! denied_calls_never_reach_the_tool_body 钉住。

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures::{FutureExt, StreamExt};
use tokio::sync::Mutex;

use super::agent::{ApprovalRequest, PendingInteraction, QuestionRequest, RuntimeDeps};
use super::tool_batch::{MAX_TOOL_CONCURRENCY, PendingToolCall};
use crate::agent::context::ContextManager;
use crate::agent::events::AgentUpdate;
use crate::agent::permission::{
    ApprovalDecision, Clearance, Decision, DecisionReason, PermissionEngine, ToolFacts,
};
use crate::agent::question::{Question, QuestionReply, QuestionResolution};
use crate::agent::runtime::AgentRunState;
use crate::agent::tools::result::spill_limit_chars;
use crate::agent::tools::{
    AgentToolSet, EventSink, ToolContext, ToolEntry, ToolEnv, ToolIdent, ToolResources, ToolResult,
};

// ─── 产出与审计 ────────────────────────────────────────────────

/// 一次工具调用的完整产出：结果 + 工具给的界面摘要（随 ToolCallEnd 事件发出）
/// + 审计事实（随结构化日志发出）
pub(crate) struct ToolCallOutcome {
    pub id: String,
    pub result: ToolResult,
    pub summary: String,
    audit: CallAudit,
}

/// 一次调用的审计事实。字段按「事后要回答什么」定：谁（agent）调了什么
/// （tool + footprint）、放没放行（cleared）、花了多久（elapsed_ms）。
struct CallAudit {
    tool: String,
    /// 过了权限门。false = 被拒、工具不存在、参数无效、已取消、审批冲突
    cleared: bool,
    /// 执行耗时。没执行的调用没有耗时——「没有」不写成 0
    elapsed_ms: Option<u64>,
    /// 判定阶段抽出的资源面：写工具的 paths 就是它改的文件
    footprint: ToolFootprint,
}

/// 一次调用声明的资源面。权限判定与审计读同一份事实——门看什么，账上记什么
#[derive(Debug, Clone, Default)]
struct ToolFootprint {
    paths: Vec<PathBuf>,
    command: Option<String>,
}

impl ToolCallOutcome {
    /// 没执行就收尾的调用：拒绝、工具不存在、参数无效、取消、审批冲突
    fn refused(
        id: String,
        tool: String,
        footprint: ToolFootprint,
        result: ToolResult,
        summary: String,
    ) -> Self {
        Self {
            id,
            result,
            summary,
            audit: CallAudit {
                tool,
                cleared: false,
                elapsed_ms: None,
                footprint,
            },
        }
    }
}

// ─── 判定结果 ──────────────────────────────────────────────────

/// 一次调用判定的去向。能不能跑只在这里出结论，执行阶段照着它走
enum Scheduled<'a> {
    /// 过了权限门：可以执行（默认与同批的其他调用并行，见 run_parallel）
    Cleared { cleared: ClearedCall<'a> },
    /// 要先问用户（审批通过后才换成 ClearedCall）
    Ask { call: CandidateCall<'a> },
    /// 不执行，带一句回灌模型的话
    Refused {
        call: &'a PendingToolCall,
        refusal: Refusal,
        footprint: ToolFootprint,
    },
}

/// 不执行的三种来由：各自的措辞与计数档位不同
enum Refusal {
    /// 权限规则 / 工具 Forbid / PreToolUse 钩子拦下。理由由判定点写好
    Denied(String),
    /// 本步工具集里没有这个工具
    Unknown,
    /// 参数解析或语义校验没过
    Invalid(String),
}

/// 过了判定、还没走到执行的一次调用。要用户点头的调用停在这一步，
/// 审批通过后才换成 ClearedCall
struct CandidateCall<'a> {
    call: &'a PendingToolCall,
    entry: &'a ToolEntry,
    args: serde_json::Value,
    note: Option<String>,
    footprint: ToolFootprint,
    /// 权限引擎的判决（钩子的结论稍后并入它）
    decision: Decision,
}

impl<'a> CandidateCall<'a> {
    fn name(&self) -> &str {
        &self.call.name
    }
}

/// 过了权限门、可以执行的一次调用。字段私有：只有本模块的判定步骤能造出来，
/// 执行函数要求它，等于要求「先过权限门」
struct ClearedCall<'a> {
    /// 权限引擎为这次调用签发的放行凭据（执行上下文的构造前提）
    clearance: Clearance,
    entry: &'a ToolEntry,
    /// 调用 id（结果与调用配对）
    id: String,
    args: serde_json::Value,
    /// 名字 / 参数被自动纠正过时的说明，执行后随结果回灌模型
    note: Option<String>,
    footprint: ToolFootprint,
}

impl ClearedCall<'_> {
    fn name(&self) -> &str {
        &self.entry.spec.name
    }
}

// ─── 几处小工具 ────────────────────────────────────────────────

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

/// 两条调用是否声明了同一个路径。同批里相交的那些按声明顺序串行（见
/// run_parallel）：后一条的写不能把前一条的改动盖掉，读也要看得见先前的写
fn shares_a_path(a: &ClearedCall<'_>, b: &ClearedCall<'_>) -> bool {
    a.footprint
        .paths
        .iter()
        .any(|path| b.footprint.paths.contains(path))
}

/// 被拒绝、工具不存在、参数无效的调用各回一条结果。名字写错时附最近邻的建议：
/// read、read_file 这类近似名是模型的常见失误，让模型下一步就能自纠，而不是接着猜
fn refusal_outcomes(scheduled: &[Scheduled<'_>], tool_set: &AgentToolSet) -> Vec<ToolCallOutcome> {
    let available = available_tools(tool_set);
    scheduled
        .iter()
        .filter_map(|item| {
            let Scheduled::Refused {
                call,
                refusal,
                footprint,
            } = item
            else {
                return None;
            };
            let (result, summary) = match refusal {
                // 措辞必须说「这个工具不存在」。
                // 说成「当前步骤不可用」，模型会以为换个时机就能用。
                // 于是反复重试同一个错名
                Refusal::Unknown => (
                    ToolResult::denied(format!(
                        "Unknown tool '{}' for this agent.{}",
                        call.name,
                        tool_hint(&call.name, &available).unwrap_or_default()
                    )),
                    format!("工具 {} 不在当前 Agent 可用集合", call.name),
                ),
                // 理由由判定点写好。能走到权限拒绝的工具名必然在集合里，仍然过一遍
                // 纠错，是为了「任何拒绝回灌都带纠错」不靠调用点自觉
                Refusal::Denied(reason) => (
                    ToolResult::denied(format!(
                        "{reason}{}",
                        tool_hint(&call.name, &available).unwrap_or_default()
                    )),
                    format!("工具 {} 被拒绝", call.name),
                ),
                // 参数解析失败时名字也可能是错的（把参数写进名字的那种调用），同样补建议
                Refusal::Invalid(message) => (
                    ToolResult::error(format!(
                        "{message}{}",
                        tool_hint(&call.name, &available).unwrap_or_default()
                    )),
                    format!("调用 {} 参数无效", call.name),
                ),
            };
            Some(ToolCallOutcome::refused(
                call.id.clone(),
                call.name.clone(),
                footprint.clone(),
                result,
                summary,
            ))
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
            .map(|call| {
                ToolCallOutcome::refused(
                    call.id.clone(),
                    call.name.clone(),
                    ToolFootprint::default(),
                    ToolResult::denied(
                        "Cancelled: the run was aborted before this tool executed".to_string(),
                    ),
                    format!("工具 {} 已取消", call.name),
                )
            }),
    );
}

// ─── 执行门本体 ────────────────────────────────────────────────

/// 一批工具调用的执行出口：权限、并发、审批、超限落盘、审计全在实现里，
/// 调用方只拿到「每条调用一个结果」
#[async_trait::async_trait]
pub(crate) trait ToolRunner: Send + Sync {
    /// 跑一批调用，交回结果——每条调用恰好一个结果，顺序按完成先后（调用方排回原序）。
    /// tool_set 是本步冻结的那一份：声明（发给模型的工具定义）与执行共用同一份，
    /// 执行侧不现查注册表——现查会把热重载后的新工具放进来，模型却没见过它的声明
    async fn run(
        &self,
        calls: &[PendingToolCall],
        scope_id: &str,
        tool_set: &AgentToolSet,
    ) -> Vec<ToolCallOutcome>;
}

/// 本轮编辑快照状态：(快照点 id, 已存文件集)；None = 本轮尚未发生编辑
pub(crate) type SnapshotTurnState = Option<(String, HashSet<PathBuf>)>;

/// 执行门：一批调用的唯一入口。轮级对象——取消令牌与编辑快照点一轮一份，
/// 起循环的地方按轮构造
pub(crate) struct ToolGate {
    /// 与循环同源的共享依赖（工具箱 / 历史 / 执行服务 / hooks / 事件出口）
    deps: RuntimeDeps,
    /// 运行时状态（工作目录、会话令牌、审批挂起槽）
    runtime: Arc<Mutex<crate::agent::runtime::AgentRuntime>>,
    /// 权限引擎（deny/ask 黑名单 + 危险路径保护；放行时签发 Clearance）
    permission: Arc<Mutex<PermissionEngine>>,
    /// 上下文管理器：执行上下文里的窗口占用从它的快照取
    context_manager: Arc<Mutex<ContextManager>>,
    /// 本轮的取消令牌：并行池与审批等待据此收尾
    cancel: tokio_util::sync::CancellationToken,
    /// 本 loop 属于哪个 agent（None = 主 agent）：执行上下文的身份与审计用它
    agent_id: Option<String>,
    /// 本轮编辑快照状态（见 SnapshotTurnState）
    snapshot_state: Arc<std::sync::Mutex<SnapshotTurnState>>,
}

impl ToolGate {
    pub(crate) fn new(
        deps: RuntimeDeps,
        runtime: Arc<Mutex<crate::agent::runtime::AgentRuntime>>,
        permission: Arc<Mutex<PermissionEngine>>,
        context_manager: Arc<Mutex<ContextManager>>,
        cancel: tokio_util::sync::CancellationToken,
        agent_id: Option<String>,
    ) -> Self {
        Self {
            deps,
            runtime,
            permission,
            context_manager,
            cancel,
            agent_id,
            snapshot_state: Arc::new(std::sync::Mutex::new(None)),
        }
    }
}

#[async_trait::async_trait]
impl ToolRunner for ToolGate {
    /// 先给每个调用出一条「能不能跑」的结论，再照着结论执行：能跑的按能否并发
    /// 分批，要问用户的依次问，被拒绝和不存在的直接回结果。工作目录从 runtime 现取
    async fn run(
        &self,
        calls: &[PendingToolCall],
        scope_id: &str,
        tool_set: &AgentToolSet,
    ) -> Vec<ToolCallOutcome> {
        let working_dir = self.runtime.lock().await.config.working_dir.clone();
        let working_dir = working_dir.as_path();
        let scheduled = self
            .schedule_calls(calls, scope_id, tool_set, working_dir)
            .await;
        self.run_scheduled(&scheduled, calls, tool_set, working_dir, scope_id)
            .await
    }
}

// ─── 四步 ──────────────────────────────────────────────────────

impl ToolGate {
    /// 判定每个调用能不能跑，分两趟。权限判定要拿闸门的锁，同步、快；钩子要起子进程，
    /// 可能挂上十秒。锁内不跑子进程，否则一条慢脚本会让整个会话的权限判定一起等
    async fn schedule_calls<'a>(
        &self,
        tool_calls: &'a [PendingToolCall],
        scope_id: &str,
        tool_set: &'a AgentToolSet,
        working_dir: &std::path::Path,
    ) -> Vec<Scheduled<'a>> {
        let (mut scheduled, candidates) = self.judge_calls(tool_calls, tool_set, working_dir).await;
        self.apply_pre_hooks(candidates, scope_id, working_dir, &mut scheduled)
            .await;
        scheduled
    }

    /// 第一步，拿着权限闸门的锁：解析并校验参数，再查权限引擎
    async fn judge_calls<'a>(
        &self,
        tool_calls: &'a [PendingToolCall],
        tool_set: &'a AgentToolSet,
        working_dir: &std::path::Path,
    ) -> (Vec<Scheduled<'a>>, Vec<CandidateCall<'a>>) {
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
                    // 留痕：参数解析失败只回给模型不够。
                    // 出了「工具卡住」这类问题，没有这条日志就查不到现场
                    // （是模型写坏了，还是参数被截断）
                    tracing::warn!(
                        tool = %call.name,
                        args_bytes = call.args_json.len(),
                        %error,
                        "工具参数解析失败"
                    );
                    self.deps
                        .sink
                        .emit(AgentUpdate::ToolCallBegin {
                            id: call.id.clone(),
                            name: call.name.clone(),
                            args: serde_json::Value::Null,
                        })
                        .await;
                    let usage = usage_hint_for(tool_set, &call.name);
                    scheduled.push(Scheduled::Refused {
                        call,
                        refusal: Refusal::Invalid(format!(
                            "参数无效（疑似输出被截断）：{error}。请重新发起该调用\n{usage}"
                        )),
                        footprint: ToolFootprint::default(),
                    });
                    continue;
                }
            };
            // 参数形状归一（单数 path 变成 files 的第一项这类）：搬过就并进同一份提示
            if let Some(shape) = crate::agent::tools::args::normalize_args(&call.name, &mut args) {
                note = merge_notes(note, Some(shape));
            }

            self.deps
                .sink
                .emit(AgentUpdate::ToolCallBegin {
                    id: call.id.clone(),
                    name: call.name.clone(),
                    args: args.clone(),
                })
                .await;

            let Some(entry) = tool_set.get(&call.name) else {
                scheduled.push(Scheduled::Refused {
                    call,
                    refusal: Refusal::Unknown,
                    footprint: ToolFootprint::default(),
                });
                continue;
            };

            // 校验排在权限之前。失败回灌模型并附用法：校验不过最常见的原因就是参数形状不对
            if let Err(message) = entry.tool().validate_input(&args) {
                scheduled.push(Scheduled::Refused {
                    call,
                    refusal: Refusal::Invalid(format!(
                        "{message}\n{}",
                        crate::agent::tools::args::usage_hint(entry.tool())
                    )),
                    footprint: ToolFootprint::default(),
                });
                continue;
            }

            // 能力面：文件类工具给路径，shell 类工具给命令，权限规则按它们匹配。
            // 同一份事实也是审计要记的东西，判定完随调用带下去
            let paths = entry.path_targets(&args, working_dir);
            let command = entry.command_target(&args);
            let decision = gate.check(&ToolFacts {
                name: &call.name,
                paths: &paths,
                command: command.as_deref(),
                provider_verdict: entry.provider_verdict().cloned(),
            });
            let footprint = ToolFootprint { paths, command };
            match decision {
                Decision::Deny { .. } => scheduled.push(Scheduled::Refused {
                    call,
                    refusal: Refusal::Denied(format!("Permission denied for tool: {}", call.name)),
                    footprint,
                }),
                decision => candidates.push(CandidateCall {
                    call,
                    entry,
                    args,
                    note,
                    footprint,
                    decision,
                }),
            }
        }
        (scheduled, candidates)
    }

    /// 第二趟，锁外：跑 PreToolUse 钩子，把它的结论和权限引擎的判定合成一条。
    /// 询问只有一条通道，一次只等一个审批，所以在这里一次问清，执行时不再把关
    async fn apply_pre_hooks<'a>(
        &self,
        candidates: Vec<CandidateCall<'a>>,
        scope_id: &str,
        working_dir: &std::path::Path,
        scheduled: &mut Vec<Scheduled<'a>>,
    ) {
        let hooks = self.hooks_snapshot();
        for candidate in candidates {
            let CandidateCall {
                call,
                entry,
                args,
                note,
                footprint,
                mut decision,
            } = candidate;
            // 引擎已经拒绝：钩子只能收紧，收不动一个拒绝，脚本不必再跑
            if let Decision::Deny { .. } = decision {
                scheduled.push(Scheduled::Refused {
                    call,
                    refusal: Refusal::Denied(format!("Permission denied for tool: {}", call.name)),
                    footprint,
                });
                continue;
            }
            // 脚本做实质检查（拦命令、审参数）要看得见上下文
            let payload = serde_json::json!({
                "event": "pre_tool_use",
                "session_id": scope_id,
                "cwd": working_dir.to_string_lossy(),
                "tool": &call.name,
                "tool_input": &args,
            });
            let pre = hooks
                .run(
                    crate::agent::hook::HookEvent::PreToolUse,
                    Some(&call.name),
                    &payload,
                )
                .await;
            // Pre 的 additionalContext 暂无附着点，结果还没产生。留痕，不静默
            if let Some(context) = &pre.additional_context {
                tracing::debug!(tool = %call.name, context = %context, "PreToolUse additionalContext（暂无回灌通道）");
            }
            // 钩子要问就转成一次真实询问，问的也只是「这次调用能不能跑」。引擎已经在
            // 问时保留引擎那份：它带着命中的规则，理由更完整，不叠第二问
            match pre.decision {
                crate::agent::hook::HookDecision::Block(message) => {
                    scheduled.push(Scheduled::Refused {
                        call,
                        refusal: Refusal::Denied(format!("blocked by PreToolUse hook: {message}")),
                        footprint,
                    });
                    continue;
                }
                crate::agent::hook::HookDecision::Ask(message) => {
                    if !matches!(decision, Decision::Ask { .. }) {
                        decision = hook_ask(&call.name, message);
                    }
                }
                crate::agent::hook::HookDecision::Pass => {}
            }
            // 引擎已放行：凭据就在判决里，调用当场换成可执行的形态
            if let Decision::Allow { clearance, .. } = decision {
                scheduled.push(Scheduled::Cleared {
                    cleared: ClearedCall {
                        clearance,
                        entry,
                        id: call.id.clone(),
                        args,
                        note,
                        footprint,
                    },
                });
                continue;
            }
            // 只剩 Ask：Deny 在上面已经出局
            scheduled.push(Scheduled::Ask {
                call: CandidateCall {
                    call,
                    entry,
                    args,
                    note,
                    footprint,
                    decision,
                },
            });
        }
    }

    /// 第三步的前半：照着判定执行。结果按完成先后收齐，调用方负责排回原始顺序
    async fn run_scheduled(
        &self,
        scheduled: &[Scheduled<'_>],
        tool_calls: &[PendingToolCall],
        tool_set: &AgentToolSet,
        working_dir: &std::path::Path,
        scope_id: &str,
    ) -> Vec<ToolCallOutcome> {
        let mut results = self
            .run_parallel(scheduled, tool_set, working_dir, scope_id)
            .await;
        results.extend(refusal_outcomes(scheduled, tool_set));
        self.run_asking(scheduled, tool_set, working_dir, scope_id, &mut results)
            .await;
        fill_cancelled(tool_calls, &mut results);
        self.record_audits(&results);
        results
    }

    /// 第二步的调度面：一批调用全部进并行池（上限 MAX_TOOL_CONCURRENCY）。
    ///
    /// 只有两种调用不跟着跑：要用户点头的（run_asking 里按序问），以及同批内
    /// 声明了同一路径的那些——它们按声明顺序串成一条链。后者是自动规则，不是
    /// 工具参数：两条写同一文件的调用并行起来，后一条的正文会把前一条的改动盖掉，
    /// 谁先落盘全看调度运气。读与写同路径也串行，读因此能看到先前的写。
    ///
    /// 取消到达时收下已就绪的结果，未完成的不再等，剩下的由收尾补「已取消」
    async fn run_parallel(
        &self,
        scheduled: &[Scheduled<'_>],
        tool_set: &AgentToolSet,
        working_dir: &std::path::Path,
        scope_id: &str,
    ) -> Vec<ToolCallOutcome> {
        let cleared: Vec<&ClearedCall<'_>> = scheduled
            .iter()
            .filter_map(|item| match item {
                Scheduled::Cleared { cleared } => Some(cleared),
                _ => None,
            })
            .collect();

        // 路径相交的调用串成一条链：后面的等前面的那条结束。释放凭据用 oneshot
        // 的发送端表示——它随先者的 future 结束（或被丢弃）一起失效，后来者拿到
        // Err 就往下走，取消时不会有谁挂在一条永远不来的信号上
        let mut releases: Vec<Vec<tokio::sync::oneshot::Sender<()>>> =
            cleared.iter().map(|_| Vec::new()).collect();
        let mut waits: Vec<Vec<tokio::sync::oneshot::Receiver<()>>> =
            cleared.iter().map(|_| Vec::new()).collect();
        for (later, call) in cleared.iter().enumerate() {
            for (earlier, other) in cleared[..later].iter().enumerate() {
                if shares_a_path(other, call) {
                    let (release, wait) = tokio::sync::oneshot::channel();
                    releases[earlier].push(release);
                    waits[later].push(wait);
                }
            }
        }

        let futs: Vec<_> = cleared
            .iter()
            .enumerate()
            .map(|(index, cleared)| {
                let holds = std::mem::take(&mut releases[index]);
                let gates = std::mem::take(&mut waits[index]);
                async move {
                    // 凭据活到本次调用结束：链上的后来者据此才开始
                    let _holds = holds;
                    for gate in gates {
                        let _ = gate.await;
                    }
                    self.run_cleared(cleared, tool_set, working_dir, scope_id)
                        .await
                }
            })
            .collect();

        let mut results = Vec::new();
        // 与取消赛跑。MCP 与网络类工具自己不看取消，这是它们唯一的可中断出口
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
        }
        results
    }

    /// 第二步的等待面：要用户点头的调用依次问、依次执行。用户点头等于一次放行，
    /// 审批窗口见 APPROVAL_WINDOW；取消后剩下的不再等人，由收尾补「已取消」
    async fn run_asking(
        &self,
        scheduled: &[Scheduled<'_>],
        tool_set: &AgentToolSet,
        working_dir: &std::path::Path,
        scope_id: &str,
        results: &mut Vec<ToolCallOutcome>,
    ) {
        for item in scheduled {
            if self.cancel.is_cancelled() {
                break;
            }
            if let Scheduled::Ask { call } = item {
                results.push(
                    self.ask_then_run(call, tool_set, working_dir, scope_id)
                        .await,
                );
            }
        }
    }

    /// 第三种也是最后一步：执行本体 + 收尾 + 审计事实。全 crate 唯一调用工具
    /// 本体的地方——手里必须有一张已放行的凭据
    async fn run_cleared(
        &self,
        cleared: &ClearedCall<'_>,
        tool_set: &AgentToolSet,
        working_dir: &std::path::Path,
        scope_id: &str,
    ) -> ToolCallOutcome {
        let started = std::time::Instant::now();
        let hooks = self.hooks_snapshot();
        let ctx = self
            .build_tool_context(
                working_dir,
                scope_id,
                cleared.id.clone(),
                cleared.clearance.clone(),
                tool_set,
            )
            .await;
        let name = cleared.name().to_string();
        let mut result = self.run_tool_body(cleared, &ctx).await;
        // 收尾（Post hook 回灌 + 超限落盘）与执行走同一份实现：审批后执行的那条
        // 路径若绕过它，hook 拦不住、大结果也不落盘
        result = self
            .finish_tool_result(&name, &cleared.args, &ctx, &hooks, result)
            .await;
        // 调用被自动纠正过（名字别名、参数修复、形状归一）而执行照常成功：结果尾部附
        // 说明与正确用法，模型下一轮自己改对，而不是每轮都靠兼容层兜底
        if let Some(note) = cleared.note.as_deref() {
            result.content.push_str(&format!(
                "\n\n[hint] 调用已被自动纠正（{note}），本次调用已按纠正后的形式执行。{}",
                crate::agent::tools::args::usage_hint(cleared.entry.tool())
            ));
        }
        let summary = cleared.entry.tool().summary(&cleared.args, &result);
        ToolCallOutcome {
            id: cleared.id.clone(),
            result,
            summary,
            audit: CallAudit {
                tool: name,
                cleared: true,
                elapsed_ms: Some(started.elapsed().as_millis() as u64),
                footprint: cleared.footprint.clone(),
            },
        }
    }

    /// 工具本体执行 + panic 隔离：单个工具 panic 不该拖垮整批与循环，转成普通
    /// 错误结果——配对、连续失败计数与界面展示全部照常
    async fn run_tool_body(&self, cleared: &ClearedCall<'_>, ctx: &ToolContext) -> ToolResult {
        match futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(
            cleared.entry.tool().execute(cleared.args.clone(), ctx),
        ))
        .await
        {
            Ok(result) => result,
            Err(payload) => {
                let reason = super::error::panic_message(&payload);
                tracing::error!(tool = %cleared.name(), reason = %reason, "tool panicked");
                ToolResult::error(format!(
                    "Tool '{}' panicked internally: {}",
                    cleared.name(),
                    reason
                ))
            }
        }
    }

    /// 工具结果收尾（两条执行路径共用）：PostToolUse hook 回灌 + 超大输出落盘。
    /// 落盘必须在 hook 之后——否则 hook 追加的检查输出不会进 artifact
    async fn finish_tool_result(
        &self,
        name: &str,
        args: &serde_json::Value,
        ctx: &ToolContext,
        hooks: &crate::agent::hook::HookEngine,
        mut result: ToolResult,
    ) -> ToolResult {
        // hook payload 的字段名是线上形状（session_id），值是业务给的关联键
        let session_id = &ctx.ident.scope_id;
        let working_dir = &ctx.env.working_dir;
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
                crate::agent::hook::HookEvent::PostToolUse,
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
        // 正文已经就是本会话的落盘产物时不再落盘：再落一次只会让模型在
        // artifact 之间循环（判据在结果上，见 ToolResult::from_artifact）
        if !result.from_artifact {
            // 阈值随窗口走：同一个固定值在小窗口上吃掉半壁、在大窗口上又太松
            let limit = spill_limit_chars(ctx.env.context_max);
            if result.content.chars().count() > limit {
                result.spill(self.deps.artifact_store.as_ref()).await;
            }
        }
        result
    }

    /// 第二步的等待面（单个调用）：等审批、落规则、取凭据、执行
    async fn ask_then_run(
        &self,
        call: &CandidateCall<'_>,
        tool_set: &AgentToolSet,
        working_dir: &std::path::Path,
        scope_id: &str,
    ) -> ToolCallOutcome {
        // 从 Ask 决策取出说明、原因与建议，随事件广播给客户端呈现
        let (message, reason, suggestions) = match &call.decision {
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
                return ToolCallOutcome::refused(
                    call.call.id.clone(),
                    call.name().to_string(),
                    call.footprint.clone(),
                    ToolResult::error("Another tool approval is already pending"),
                    format!("{} 审批冲突（已有挂起审批）", call.name()),
                );
            }
            runtime.pending_interaction = Some(PendingInteraction::Approval {
                request: ApprovalRequest {
                    approval_id: approval_id.clone(),
                    tool_name: call.name().to_string(),
                    args: call.args.clone(),
                    message: message.clone(),
                    reason: reason.clone(),
                    suggestions: suggestions.clone(),
                },
                reply: approval_tx,
            });
            runtime.set_state(AgentRunState::WaitingForUser);
        }

        self.deps
            .sink
            .emit(AgentUpdate::PermissionRequired {
                approval_id,
                tool_name: call.name().to_string(),
                args: call.args.clone(),
                message,
                reason,
                suggestions,
            })
            .await;

        // 等用户点头。取消、超时、通道关闭一律当作拒绝
        let approval: ApprovalDecision = tokio::select! {
            _ = self.cancel.cancelled() => ApprovalDecision::Deny,
            received = tokio::time::timeout(APPROVAL_WINDOW, approval_rx) => match received {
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

        // 落规则并取凭据：AllowAlways 与 DenyAlways 生效，AllowOnce 与 Deny 没有
        // 规则副作用；只有允许的两档拿到凭据
        let clearance = self.permission.lock().await.apply_approval(&approval);
        let Some(clearance) = clearance else {
            return ToolCallOutcome::refused(
                call.call.id.clone(),
                call.name().to_string(),
                call.footprint.clone(),
                ToolResult::denied(format!("Permission denied for tool: {}", call.name())),
                format!("工具 {} 被用户拒绝", call.name()),
            );
        };

        let cleared = ClearedCall {
            clearance,
            entry: call.entry,
            id: call.call.id.clone(),
            args: call.args.clone(),
            note: call.note.clone(),
            footprint: call.footprint.clone(),
        };
        self.run_cleared(&cleared, tool_set, working_dir, scope_id)
            .await
    }

    /// 第四步：每个调用一条结构化记录。进日志不进事件流——审计是运维与复盘
    /// 用的，客户端界面不需要它，线上形状也就不动
    fn record_audits(&self, results: &[ToolCallOutcome]) {
        let agent = self.agent_name();
        for outcome in results {
            let audit = &outcome.audit;
            tracing::info!(
                tool = %audit.tool,
                agent = %agent,
                cleared = audit.cleared,
                elapsed_ms = ?audit.elapsed_ms,
                paths = ?audit.footprint.paths,
                command = ?audit.footprint.command,
                outcome = ?outcome.result.outcome,
                "tool call"
            );
        }
    }

    /// 钩子集合热重载：调用前克隆当前快照。clone-on-read 是有意设计——
    /// 收尾的 Post 判定用同一份 hook 集合（中途 reload 不影响进行中的工具），
    /// 且 std RwLock guard 不能跨 await
    fn hooks_snapshot(&self) -> crate::agent::hook::HookEngine {
        self.deps
            .hooks
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 这次执行属于哪个 agent（主 agent 恒 main）
    fn agent_name(&self) -> String {
        self.agent_id.clone().unwrap_or_else(|| "main".to_string())
    }

    /// 构造工具执行上下文。凭据是构造前提——拿不到权限门的放行，就造不出上下文
    async fn build_tool_context(
        &self,
        working_dir: &std::path::Path,
        scope_id: &str,
        call_id: String,
        clearance: Clearance,
        tool_set: &AgentToolSet,
    ) -> ToolContext {
        let snap = self.context_manager.lock().await.snapshot();
        let scope_cancel = self.runtime.lock().await.scope_cancel.clone();
        ToolContext {
            ident: ToolIdent {
                call_id,
                scope_id: scope_id.to_string(),
                agent_id: self.agent_name(),
            },
            env: ToolEnv {
                working_dir: working_dir.to_path_buf(),
                cancel: self.cancel.clone(),
                scope_cancel,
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
                file_tracker: self.deps.execution.file_tracker.clone(),
                ask: std::sync::Arc::new(LoopAskSink {
                    runtime: self.runtime.clone(),
                    sink: self.deps.sink.clone(),
                    cancel: self.cancel.clone(),
                }),
                snapshot: {
                    // 快照出口：本轮首次编辑时开点、同文件只存一次——存的是
                    // 「本轮起点」的原文（撤销语义 = 退回本轮之前）。开不了点、
                    // 存不进都静默放弃：快照是安全带，不能阻塞编辑本身
                    let store = self.deps.edit_snapshots.clone();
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
            capabilities: self.deps.execution.capabilities.clone(),
            artifacts: self.deps.artifact_store.clone(),
            progress: self.deps.sink.clone(),
            clearance,
        }
    }
}

// ─── 审批窗口 ──────────────────────────────────────────────────

/// 审批窗口：用户离开座位时挂起的调用不能永远占着运行（等不到就按拒绝收尾）
const APPROVAL_WINDOW: Duration = Duration::from_secs(120);

/// AskSink 的 runtime 实现（ask_user 的等待端）：与审批
///（ask_then_run）同构——挂起槽 + 事件广播 + select 等待。
/// 引擎侧兜底（取消 / 窗口到点 / 通道关闭）按「放弃」返回（无安全含义，
/// 与审批的 fail-safe Deny 不同）
struct LoopAskSink {
    runtime: Arc<Mutex<crate::agent::runtime::AgentRuntime>>,
    sink: Arc<dyn EventSink>,
    cancel: tokio_util::sync::CancellationToken,
}

/// 引擎侧放弃的回执：这些收尾都不是用户的选择，不能标成「用户作答」——
/// 模型据此保守处理，历史上也看得出「没人答」而不是「答了空」
fn dismissed_reply() -> QuestionReply {
    QuestionReply {
        answers: Vec::new(),
        resolution: QuestionResolution::Dismissed,
    }
}

#[async_trait::async_trait]
impl crate::agent::tools::AskSink for LoopAskSink {
    async fn ask(
        &self,
        questions: Vec<Question>,
        auto_resolution_ms: Option<u64>,
    ) -> QuestionReply {
        let (tx, rx) = tokio::sync::oneshot::channel::<QuestionReply>();
        {
            let mut rt = self.runtime.lock().await;
            // 已有挂起交互（审批或另一提问）不排队：按放弃返回，模型可稍后重试
            if rt.pending_interaction.is_some() {
                return dismissed_reply();
            }
            rt.pending_interaction = Some(PendingInteraction::Question {
                reply: tx,
                request: QuestionRequest {
                    questions: questions.clone(),
                    auto_resolution_ms,
                },
            });
            rt.set_state(AgentRunState::WaitingForUser);
        }
        // auto_resolution_ms 交给客户端：非阻塞问题到点由 UI 用「推荐项 / 最佳判断」
        // 自动解决（可被用户的任何输入打断）。引擎侧只做长兜底超时
        self.sink
            .emit(AgentUpdate::UserQuestionRequired {
                questions,
                auto_resolution_ms,
            })
            .await;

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
    // 模型常把参数一起塞进名字（read_file path=a.txt）：只对首个 token 建议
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
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::agent::config::AgentConfig;
    use crate::agent::context::{ContextLimits, ContextPolicy, ContextProjector};
    use crate::agent::event_stream::AgentEventStream;
    use crate::agent::hook::HookEngine;
    use crate::agent::permission::engine::RuleSet;
    use crate::agent::permission::{Behavior, PermissionEngine, RuleValue};
    use crate::agent::runtime::{AgentRuntime, ExecutionResources, RuntimeDeps};
    use crate::agent::tool_stats::AgentStats;
    use crate::agent::tools::registry::ToolHandler;
    use crate::agent::tools::{
        FsTool, HistoryQuery, HistorySearchHit, Outcome, ShellTool, Tool, ToolRegistry,
    };
    use crate::model::ModelRegistry;
    use crate::tests::NoCompaction;

    // ─── 不变量：执行必须先过权限门 ───────────────────────────

    /// 改文件的探针：交出要写的路径
    struct ProbeWrite {
        runs: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl Tool for ProbeWrite {
        fn name(&self) -> &str {
            "probe_write"
        }
        fn description(&self) -> &str {
            "写文件探针"
        }
        fn input_schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }
        fn summary(&self, _: &serde_json::Value, _: &ToolResult) -> String {
            "探针".to_string()
        }
        async fn execute(&self, _: serde_json::Value, _: &ToolContext) -> ToolResult {
            self.runs.fetch_add(1, Ordering::SeqCst);
            ToolResult::ok("wrote")
        }
    }

    impl FsTool for ProbeWrite {
        fn path_targets(
            &self,
            _: &serde_json::Value,
            working_dir: &std::path::Path,
        ) -> Vec<PathBuf> {
            vec![working_dir.join("probe.txt")]
        }
    }

    /// 起进程的探针：交出要跑的命令
    struct ProbeShell {
        runs: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl Tool for ProbeShell {
        fn name(&self) -> &str {
            "probe_shell"
        }
        fn description(&self) -> &str {
            "起进程探针"
        }
        fn input_schema(&self) -> serde_json::Value {
            serde_json::json!({"type": "object"})
        }
        fn summary(&self, _: &serde_json::Value, _: &ToolResult) -> String {
            "探针".to_string()
        }
        async fn execute(&self, _: serde_json::Value, _: &ToolContext) -> ToolResult {
            self.runs.fetch_add(1, Ordering::SeqCst);
            ToolResult::ok("ran")
        }
    }

    impl ShellTool for ProbeShell {
        fn command_target(&self, _: &serde_json::Value) -> Option<String> {
            Some("rm -rf probe".to_string())
        }
    }

    struct NoHistory;

    impl crate::agent::tools::HistoryQuerySource for NoHistory {
        fn search(&self, _query: HistoryQuery) -> Result<Vec<HistorySearchHit>, String> {
            Ok(Vec::new())
        }
    }

    fn pending(id: &str, name: &str) -> PendingToolCall {
        PendingToolCall {
            id: id.to_string(),
            name: name.to_string(),
            args_json: "{}".to_string(),
            name_note: None,
        }
    }

    fn pending_with_args(id: &str, name: &str, args: serde_json::Value) -> PendingToolCall {
        PendingToolCall {
            args_json: args.to_string(),
            ..pending(id, name)
        }
    }

    /// 最小执行门夹具：deps 全用空实现，只有工具箱与权限引擎由用例给。
    /// 不真起 provider / 执行服务——run 用不到它们。交回的会话 id 本用例独一份：
    /// 工具产物落在它的会话目录下，用例拿它喂 run
    async fn gate_fixture(
        registry: Arc<ToolRegistry>,
        engine: PermissionEngine,
        working_dir: &std::path::Path,
    ) -> (ToolGate, AgentToolSet, String) {
        crate::tests::init_test_data_root();
        let session = crate::tests::unique_scope_id("gate");
        let deps = RuntimeDeps {
            models: Arc::new(std::sync::RwLock::new(ModelRegistry::empty())),
            tools: registry.clone(),
            context_limits: Arc::new(std::sync::RwLock::new(ContextLimits::default())),
            execution: Arc::new(ExecutionResources::new_for_test()),
            hooks: Arc::new(std::sync::RwLock::new(HookEngine::new(vec![]))),
            artifact_store: Arc::new(crate::tests::TestArtifactStore),
            edit_snapshots: Arc::new(crate::tests::TestEditSnapshots),
            stats: Arc::new(AgentStats::new()),
            sink: Arc::new(AgentEventStream::new(session.clone(), "main")),
            projector: Arc::new(ContextProjector),
            transform: Arc::new(NoCompaction),
            surface: Arc::new(crate::tests::AllToolsSurface),
            prompt: Arc::new(crate::tests::TestPrompt::default()),
            probe: Arc::new(crate::tests::TestProbe),
            sensitive_files: Vec::new(),
            persist_fn: Arc::new(|_| Ok(())),
            input_persist_fn: Arc::new(|_| Ok(())),
            history: Arc::new(NoHistory),
        };
        let mut runtime = AgentRuntime::new(
            AgentConfig {
                working_dir: working_dir.to_path_buf(),
                ..AgentConfig::default()
            },
            &ContextPolicy::default(),
            Vec::new(),
            tokio_util::sync::CancellationToken::new(),
            deps.clone(),
        );
        runtime.permission = Arc::new(Mutex::new(engine));
        let runtime = Arc::new(Mutex::new(runtime));
        let (cancel, context_manager, permission) = {
            let rt = runtime.lock().await;
            (
                rt.cancel.clone(),
                rt.context_manager.clone(),
                rt.permission.clone(),
            )
        };
        let gate = ToolGate::new(deps, runtime, permission, context_manager, cancel, None);
        let tool_set = AgentToolSet::resolve(&registry, &registry.all_names(), &[], &[], 0);
        (gate, tool_set, session)
    }

    /// 会改文件或起进程的工具，执行必须先过权限门。
    ///
    /// 两级防线。类型面：工具本体只在 crate 内可见，执行上下文又要求权限引擎
    /// 签发的 Clearance，而它的构造函数只在权限域里可见——绕过本模块跑工具，
    /// 编译不过。行为面：这条用例把
    /// 两个探针（一个交路径、一个交命令）装进注册表，给它们配 deny 规则，整批
    /// 走唯一入口 run，断言工具本体一次都没跑。两条缺一不可：类型面
    /// 管不到「拿到凭据后再自己调本体」，行为面管不到「另开一条执行路径」
    #[tokio::test]
    async fn denied_calls_never_reach_the_tool_body() {
        let writes = Arc::new(AtomicUsize::new(0));
        let shells = Arc::new(AtomicUsize::new(0));
        let registry = Arc::new(crate::tests::probe_registry());
        registry.register_fs(ProbeWrite {
            runs: writes.clone(),
        });
        registry.register_shell(ProbeShell {
            runs: shells.clone(),
        });
        // 探针的能力事实要真交得出来，否则「跑起来了没」的判定没意义
        assert_eq!(
            registry
                .get("probe_write")
                .expect("探针已注册")
                .path_targets(&serde_json::json!({}), std::path::Path::new("."))
                .len(),
            1
        );
        assert!(matches!(
            registry.get("probe_shell").expect("探针已注册").handler,
            ToolHandler::Shell(_)
        ));

        let mut rules = RuleSet::default();
        rules.add_runtime(RuleValue::tool("probe_write"), Behavior::Deny);
        rules.add_runtime(RuleValue::tool("probe_shell"), Behavior::Deny);
        let dir = tempfile::tempdir().expect("系统临时目录不可用");
        let (gate, tool_set, session) = gate_fixture(
            registry,
            PermissionEngine::with_rules(rules, false),
            dir.path(),
        )
        .await;

        let calls = vec![
            pending("call-write", "probe_write"),
            pending("call-shell", "probe_shell"),
            pending("call-time", "current_time"),
        ];
        let outcomes = gate.run(&calls, &session, &tool_set).await;

        assert_eq!(
            writes.load(Ordering::SeqCst),
            0,
            "改文件的工具没被放行就跑起来了"
        );
        assert_eq!(
            shells.load(Ordering::SeqCst),
            0,
            "起进程的工具没被放行就跑起来了"
        );
        assert_eq!(outcomes.len(), calls.len(), "每个调用恰好一条产出");

        let by_id = |id: &str| {
            outcomes
                .iter()
                .find(|outcome| outcome.id == id)
                .unwrap_or_else(|| panic!("调用 {id} 没有配对的结果"))
        };
        for id in ["call-write", "call-shell"] {
            let outcome = by_id(id);
            assert_eq!(outcome.result.outcome, Outcome::Denied, "{id} 该被拒绝");
            assert!(!outcome.audit.cleared, "{id} 的审计要记「没放行」");
            assert_eq!(outcome.audit.elapsed_ms, None, "没执行的调用没有耗时");
        }
        // 账上记着它想碰什么：这就是「谁改了哪个文件」的那一半
        assert_eq!(by_id("call-write").audit.footprint.paths.len(), 1);
        assert_eq!(
            by_id("call-shell").audit.footprint.command.as_deref(),
            Some("rm -rf probe")
        );
        // 放行的那条照常跑，审计记「放行 + 耗时」
        let allowed = by_id("call-time");
        assert!(allowed.audit.cleared);
        assert!(allowed.audit.elapsed_ms.is_some());
    }

    // ─── 未知工具名纠错 ───────────────────────────────────────

    /// 一批调用默认并行：四条命令各自先落下标记文件，再等最后一条的标记出现，
    /// 等不到就打印 blocked。并行时四份标记几乎同时到位，串行时第一条只能干等
    /// 到自己的截止时间——判定看的是结果内容，不靠墙上时钟排序
    #[tokio::test]
    async fn a_batch_of_read_only_commands_runs_in_parallel() {
        let dir = tempfile::tempdir().expect("系统临时目录不可用");
        let registry = Arc::new(crate::tests::probe_registry());
        let (gate, tool_set, session) = gate_fixture(
            registry,
            PermissionEngine::with_rules(RuleSet::default(), false),
            dir.path(),
        )
        .await;

        let barrier = |index: usize| {
            format!(
                "$deadline = (Get-Date).AddSeconds(4); \
                 New-Item -ItemType File 'barrier-{index}' -Force | Out-Null; \
                 while (-not (Test-Path 'barrier-4')) {{ \
                   if ((Get-Date) -gt $deadline) {{ 'blocked'; exit 0 }}; \
                   Start-Sleep -Milliseconds 50 }}; 'ok'"
            )
        };
        let calls: Vec<PendingToolCall> = (1..=4)
            .map(|index| {
                pending_with_args(
                    &format!("call-{index}"),
                    "shell_exec",
                    serde_json::json!({
                        "command": barrier(index),
                        "description": format!("并行探针 {index}"),
                    }),
                )
            })
            .collect();

        let outcomes = gate.run(&calls, &session, &tool_set).await;

        let blocked: Vec<&str> = outcomes
            .iter()
            .filter(|outcome| outcome.result.content.contains("blocked"))
            .map(|outcome| outcome.id.as_str())
            .collect();
        assert!(blocked.is_empty(), "这些调用没能并行跑：{blocked:?}");
        for outcome in &outcomes {
            assert!(
                outcome.result.content.contains("ok"),
                "{}: {}",
                outcome.id,
                outcome.result.content
            );
        }
    }

    /// 同批里声明同一路径的调用按声明顺序串行：写在读之前，读看得见刚写下的内容。
    /// 这条规则是调度层的自动判定（看工具交出的路径事实），不是工具参数
    #[tokio::test]
    async fn a_batch_sharing_a_path_runs_in_declaration_order() {
        let dir = tempfile::tempdir().expect("系统临时目录不可用");
        let registry = Arc::new(crate::tests::probe_registry());
        let (gate, tool_set, session) = gate_fixture(
            registry,
            PermissionEngine::with_rules(RuleSet::default(), false),
            dir.path(),
        )
        .await;

        let calls = vec![
            pending_with_args(
                "call-write",
                "write_file",
                serde_json::json!({"path": "shared.txt", "content": "from-write"}),
            ),
            pending_with_args(
                "call-read",
                "read_file",
                serde_json::json!({"path": "shared.txt"}),
            ),
        ];
        let outcomes = gate.run(&calls, &session, &tool_set).await;

        let by_id = |id: &str| {
            outcomes
                .iter()
                .find(|outcome| outcome.id == id)
                .unwrap_or_else(|| panic!("调用 {id} 没有配对的结果"))
        };
        assert!(
            !by_id("call-write").result.is_error(),
            "写应当成功：{}",
            by_id("call-write").result.content
        );
        assert!(
            by_id("call-read").result.content.contains("from-write"),
            "读应看到刚才那次写：{}",
            by_id("call-read").result.content
        );
    }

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

    /// 词序颠倒（read_file ↔ read_file）：编辑距离是 9，纯距离会判成不相干。
    /// 于是只给一屏可用清单。
    /// 模型下一轮往往继续用同一个错名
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

    /// 名字里夹带参数（read_file path=a.txt）时按首个 token 建议；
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
