//! TaskOps — 长任务控制面（02 阶段七）
//!
//! 三个动作覆盖登记表里的受管执行单元（后台命令、来源创建的长期对象）：
//! - task_list     列出本 agent 仍在运行或待机的对象
//! - task_output   读某个任务的输出（走登记行自带的输出源；后台命令=落盘文件续读）
//! - task_terminate 终止某个任务（任务自己的令牌/句柄，不动别的）
//!
//! 子 Agent 不在这里：它是会话域的对话伙伴，控制面是 agent_list /
//! send_to_sub_agent / release_agent（见 sessions/agent_tools.rs）

use std::sync::Arc;

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use crate::agent::tasks::TaskRegistry;
use crate::agent::tools::{Tool, ToolContext, ToolResult, parse_tool_args, schema_for};

/// 工具域对统一登记表的访问
fn registry(ctx: &ToolContext) -> Arc<TaskRegistry> {
    ctx.resources.tasks.clone()
}

// ─── task_list ───────────────────────────────────────────────

pub struct TaskList;

#[derive(Deserialize, JsonSchema)]
struct TaskListArgs {
    /// Optional source id from source_list, for example builtin:shell
    #[serde(default)]
    source_id: Option<String>,
}

#[async_trait]
impl Tool for TaskList {
    fn name(&self) -> &str {
        "task_list"
    }
    fn description(&self) -> &str {
        "List this agent's running commands, optionally filtered by source id"
    }
    fn input_schema(&self) -> Value {
        schema_for::<TaskListArgs>()
    }
    fn prompt(&self) -> &str {
        "List the active long-running tasks of this session.\n\
         **When to use**: after starting a background command (shell_exec run_in_background). \
         Finished tasks are omitted; their completion message still contains the task id, \
         and task_output can read that id directly.\n\
         Pass source_id to inspect tasks owned by one source. Progress is shown when available.\n\
         Do not call this in a loop to watch status — roster pushes and completion notices \
         update on their own.\n\
         Use task_output to read a task's output; task_terminate to stop one."
    }

    fn summary(&self, _args: &Value, _result: &ToolResult) -> String {
        "列出长任务".into()
    }

    fn is_concurrency_safe(&self, _: &Value) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolResult {
        let a: TaskListArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(e),
        };
        let tasks = registry(ctx)
            .list_active_for_agent(&ctx.ident.agent_id)
            .into_iter()
            .filter(|task| {
                a.source_id.as_deref().is_none_or(|source_id| {
                    task.kind
                        .source()
                        .is_some_and(|task_source| task_source.as_str() == source_id)
                })
            })
            .collect::<Vec<_>>();
        if tasks.is_empty() {
            return ToolResult::ok("No long-running tasks.");
        }
        let mut out = String::new();
        for t in tasks {
            out.push_str(&format!(
                "[{}] {} — {} (started {}){}\n",
                t.kind.display_name(),
                t.id,
                t.status.label(),
                t.started_at,
                summary_head(&t.summary),
            ));
        }
        ToolResult::ok(out.trim_end().to_string())
    }
}

fn summary_head(s: &str) -> String {
    if s.is_empty() {
        String::new()
    } else {
        let cut = s.floor_char_boundary(s.len().min(80));
        format!("：{}", &s[..cut])
    }
}

// ─── task_output ─────────────────────────────────────────────

/// 同一任务在运行中允许再次查看的最小间隔：完成通知自带 exit 状态与
/// 输出尾部、会自动到达，短窗口内反复查是纯轮询（提示词说了不算，
/// 守卫要兜底——实拍子 agent 每隔几秒查一次）
const OUTPUT_CHECK_MIN_INTERVAL: std::time::Duration = std::time::Duration::from_secs(10);
/// 单次调用最多读几个任务的输出：批量查省轮次，再多是一次手滑
const MAX_TASK_IDS_PER_CALL: usize = 5;

#[derive(Default)]
pub struct TaskOutput {
    /// task_id → 最近一次读输出的时刻（工具集进程内单例，任务 id 全局唯一）。
    /// 只节流「运行中」的重复查看；已结束的任务随便读（查结果没有轮询问题）
    recent_checks: std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>,
}

#[derive(Deserialize, JsonSchema)]
struct TaskOutputArgs {
    /// Task handles from task_list (1..=5): read several tasks in one call
    task_ids: Vec<String>,
    /// Skip this many chars of the stored output file (background tasks; default 0)
    #[serde(default)]
    offset: Option<usize>,
}

#[async_trait]
impl Tool for TaskOutput {
    fn name(&self) -> &str {
        "task_output"
    }
    fn description(&self) -> &str {
        "Read task output plus live status (running / done / failed, start time). \
         Never empty: a running task reports what it printed so far. Background command = \
         spill file (resumable via offset). Pass several ids in one call instead of one \
         call per task"
    }
    fn input_schema(&self) -> Value {
        schema_for::<TaskOutputArgs>()
    }
    fn prompt(&self) -> &str {
        "Read the output of a long-running task.\n\
         **A running task is not a reason to call this**: don't check whether it finished —\n\
         end your turn and the completion notice (exit status + output tail) wakes you.\n\
         Read while it still runs only for a concrete need: it looks hung, or you must\n\
         inspect mid-flight output to decide the next step.\n\
         Every call returns a status header ([kind] handle · status · started) followed \
         by what the task has printed so far — so one call tells you whether it is \
         still running and what it last said.\n\
         **Batch**: `task_ids` is an array (1..=5): read several tasks in ONE call, not \
         one call per task. Each id gets its own section; a missing or throttled task \
         doesn't fail the others.\n\
         **When to use**: a completion notice arrived and the tail isn't enough; \
         or you need mid-flight progress on a running task.\n\
         Background commands return the full spill file — pass `offset` to resume \
         reading large outputs.\n\
         Re-checking every few seconds just to see whether it finished is polling and \
         wastes turns."
    }

    fn summary(&self, args: &Value, result: &ToolResult) -> String {
        let ids = args
            .get("task_ids")
            .and_then(|v| v.as_array())
            .map(|list| list.len())
            .unwrap_or(0);
        let head = args
            .get("task_ids")
            .and_then(|v| v.as_array())
            .and_then(|list| list.first())
            .and_then(|v| v.as_str())
            .unwrap_or("?");
        if result.is_error() {
            match ids {
                0 | 1 => format!("读任务 {head} 输出失败"),
                n => format!("读 {n} 个任务输出失败"),
            }
        } else {
            match ids {
                0 | 1 => format!("读任务 {head} 的输出"),
                n => format!("读 {n} 个任务的输出"),
            }
        }
    }

    fn is_concurrency_safe(&self, _: &Value) -> bool {
        true
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolResult {
        let a: TaskOutputArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(e),
        };
        if a.task_ids.is_empty() {
            return ToolResult::error("Invalid args: task_ids is empty (give 1..=5 ids)");
        }
        if a.task_ids.len() > MAX_TASK_IDS_PER_CALL {
            return ToolResult::error(format!(
                "Too many task ids in one call ({}), max {MAX_TASK_IDS_PER_CALL}",
                a.task_ids.len()
            ));
        }
        // 逐个读：单个任务的失败（不存在 / 节流 / 无输出）只占自己那段，
        // 不拖垮整批（与 read_file 批量同一纪律）
        let mut sections = Vec::with_capacity(a.task_ids.len());
        let mut failures = 0usize;
        for id in &a.task_ids {
            match self.read_one(id, a.offset, ctx).await {
                Ok(section) => sections.push(section),
                Err(message) => {
                    failures += 1;
                    sections.push(message);
                }
            }
        }
        let joined = sections.join("\n\n");
        if failures == a.task_ids.len() {
            return ToolResult::soft_error(joined);
        }
        ToolResult::ok(joined)
    }
}

impl TaskOutput {
    /// 读一个任务：状态头 + 输出（或说明「为什么现在没必要看」）
    async fn read_one(
        &self,
        task_id: &str,
        offset: Option<usize>,
        ctx: &ToolContext,
    ) -> Result<String, String> {
        let Some(task) = registry(ctx).find_for_agent(&ctx.ident.agent_id, task_id) else {
            return Err(format!(
                "任务 {task_id} 不存在（已结束的任务会从列表移除，完成通知已带输出尾部）；\
                 用 task_list 查看仍在运行的任务"
            ));
        };
        // 运行中节流：短期内重复查看同一任务直接拒绝，并说明为什么不必查
        if matches!(task.status, crate::agent::tasks::TaskStatus::Running)
            && let Some(wait) = self.throttle_check(&task.id)
        {
            return Err(format!(
                "任务 {} 还在跑，{wait} 秒后再看也不迟：完成通知会自动到达\
                 （带 exit 状态与输出尾部，那一刻你就被叫醒）。现在先做别的事，\
                 或结束本轮等通知——反复查看只是在烧轮次",
                task.id
            ));
        }
        // 统一读法：登记行自带的输出源（创建时声明），不按种类分派——
        // 本工具因此不认识任何实体的内部
        let Some(output) = &task.output else {
            return Err(format!(
                "任务 {} 没有可读输出（该类任务不产增量输出，等它的完成通知即可）",
                task.id
            ));
        };
        let text = output.read(offset).await.unwrap_or_default();
        let suffix = if task.kind.is_background_command() && offset.is_some() {
            // 落盘文件支持续读，报 offset 信息帮模型续读
            "

(offset 续读)"
        } else {
            ""
        };
        // 永远带状态头：一次调用就回答「还在跑吗 / 从什么时候开始 / 最近输出了什么」。
        // 空结果是最糟的返回——模型分不清「没启动」「在编译」「卡住了」，
        // 只能反复轮询或另起一条命令。
        // 运行中报「已运行多久、最后一次输出在多久前」：光有 running 分不出
        // 「刚启动」与「静默十分钟」，后者往往在等输入或已卡死。
        // 已结束只报实际跑了多久：拿「现在减开始」算，一条结束的任务会随着
        // 查看时间一直涨，读的人以为它还在跑
        let terminal = task.status.is_terminal();
        let elapsed = human_elapsed(
            &task.started_at,
            terminal.then_some(task.updated_at.as_str()),
        );
        let silent = if terminal {
            None
        } else {
            output
                .last_output_at()
                .await
                .and_then(|at| std::time::SystemTime::now().duration_since(at).ok())
                .map(human_duration)
        };
        let clock = status_clock(terminal, elapsed.as_deref(), silent.as_deref());
        let body = if text.trim().is_empty() {
            match (&elapsed, &silent) {
                // 空输出 + 有时间就等于给了判断依据：刚启动 vs 静默太久
                (Some(run), Some(quiet)) => format!(
                    "（暂无输出：已运行 {run}，最后一次写出在 {quiet} 前——\
                     长时间没有新输出通常是在编译，或在等待输入）"
                ),
                _ => "（暂无输出）".to_string(),
            }
        } else {
            text
        };
        Ok(format!(
            "[{}] {} · {}{clock} · started {}\n\n{body}{suffix}",
            task.kind.display_name(),
            task.id,
            task.status.label(),
            started_display(&task.started_at),
        ))
    }
}

impl TaskOutput {
    /// 运行中任务的查看节流：距上次查看不足最小间隔返回还需等待的秒数，
    /// 否则记录本次时刻放行。顺带清理过窗条目（表只随「有人在等的任务」
    /// 增长，天然很小，不需要上限）
    fn throttle_check(&self, task_id: &str) -> Option<u64> {
        let now = std::time::Instant::now();
        let mut checks = self.recent_checks.lock().unwrap_or_else(|e| e.into_inner());
        checks.retain(|_, at| now.duration_since(*at) < OUTPUT_CHECK_MIN_INTERVAL);
        if let Some(last) = checks.get(task_id) {
            let wait = OUTPUT_CHECK_MIN_INTERVAL.saturating_sub(now.duration_since(*last));
            return Some(wait.as_secs().max(1));
        }
        checks.insert(task_id.to_string(), now);
        None
    }
}

/// 跑了多久，写成人读的形式。ended_at 是 None 表示还在跑，算到现在；给了
/// 就是起止两个时刻之差（已结束的任务，时长不随查看时间继续涨）。
/// 任一时刻解析不了 = None，头部不显示
fn human_elapsed(started_at: &str, ended_at: Option<&str>) -> Option<String> {
    let started = chrono::DateTime::parse_from_rfc3339(started_at).ok()?;
    let Some(ended) = ended_at else {
        let dur = chrono::Utc::now().signed_duration_since(started.with_timezone(&chrono::Utc));
        return dur.to_std().ok().map(human_duration);
    };
    let ended = chrono::DateTime::parse_from_rfc3339(ended).ok()?;
    ended
        .signed_duration_since(started)
        .to_std()
        .ok()
        .map(human_duration)
}

/// 状态头里的时间部分。还在跑的说「已运行」，可以带「最后输出多久前」；
/// 已结束的说「运行了」，只报一个定下来的时长
fn status_clock(terminal: bool, elapsed: Option<&str>, silent: Option<&str>) -> String {
    let Some(run) = elapsed else {
        return silent
            .map(|quiet| format!(" · 最后输出 {quiet} 前"))
            .unwrap_or_default();
    };
    if terminal {
        return format!(" · 运行了 {run}");
    }
    match silent {
        Some(quiet) => format!(" · 已运行 {run} · 最后输出 {quiet} 前"),
        None => format!(" · 已运行 {run}"),
    }
}

/// started_at 的显示形式：存的是 UTC RFC 3339，展示转本地（带偏移）——
/// 模型看到的时间戳与 current_time 同一格式、同一时区，不再对不上
fn started_display(started_at: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(started_at)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, false)
        })
        .unwrap_or_else(|_| started_at.to_string())
}

/// 时长的人读形式：45s / 3m12s / 1h05m
fn human_duration(d: std::time::Duration) -> String {
    let secs = d.as_secs();
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m{:02}s", secs / 60, secs % 60),
        _ => format!("{}h{:02}m", secs / 3600, (secs % 3600) / 60),
    }
}

// ─── task_terminate ──────────────────────────────────────────

pub struct TaskTerminate;

#[derive(Deserialize, JsonSchema)]
struct TaskTerminateArgs {
    /// Task handle from task_list: the id of a background command
    task_id: String,
}

#[async_trait]
impl Tool for TaskTerminate {
    fn name(&self) -> &str {
        "task_terminate"
    }
    fn description(&self) -> &str {
        "Terminate one long-running task (background command) by id — other tasks of the \
         session are not affected"
    }
    fn input_schema(&self) -> Value {
        schema_for::<TaskTerminateArgs>()
    }
    fn prompt(&self) -> &str {
        "Terminate one long-running task.\n\
         **When to use**: the task became irrelevant, is stuck, or its output shows \
         it went the wrong way. Only this task stops — sibling tasks keep running.\n\
         Sub agents are NOT tasks: steer them with send_to_sub_agent, free the slot with \
         release_agent."
    }

    fn summary(&self, args: &Value, _result: &ToolResult) -> String {
        let id = args.get("task_id").and_then(|v| v.as_str()).unwrap_or("?");
        format!("终止单项任务 {id}")
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolResult {
        let a: TaskTerminateArgs = match parse_tool_args(args) {
            Ok(a) => a,
            Err(e) => return ToolResult::error(e),
        };
        let Some(task) = registry(ctx).find_for_agent(&ctx.ident.agent_id, &a.task_id) else {
            return ToolResult::soft_error(format!(
                "任务 {} 不存在（已结束的任务无需终止）；用 task_list 查看仍在运行的任务",
                a.task_id
            ));
        };
        if task.status.is_terminal() {
            return ToolResult::ok(format!(
                "任务 {} 已结束（{}），无需终止",
                a.task_id,
                task.status.label()
            ));
        }
        // 统一停止：调登记行上创建者声明的停止入口（不按种类分派——
        // 后台命令=取消令牌、进程=终止摘除、子 agent=打断当前轮），
        // 终态由各自的收尾方落定
        let Some(stop) = &task.stop else {
            return ToolResult::soft_error(format!(
                "任务 {} 没有终止入口，只能等它自然结束（完成通知会送达）",
                a.task_id
            ));
        };
        if stop.stop().await {
            ToolResult::ok(format!("任务 {} 已请求停止。", a.task_id))
        } else {
            ToolResult::ok(format!("任务 {} 已结束。", a.task_id))
        }
    }
}

// ─── 注册 ────────────────────────────────────────────────────

pub fn register_all(reg: &super::registry::ToolRegistry) {
    let source = super::SourceId::builtin("tasks");
    reg.register_in(source.clone(), Arc::new(TaskList));
    reg.register_in(source.clone(), Arc::new(TaskOutput::default()));
    reg.register_in(source, Arc::new(TaskTerminate));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 运行中任务的查看节流：首次放行、窗口内第二次拒绝并给出等待秒数，
    /// 不同任务互不影响
    #[test]
    fn output_check_is_throttled_per_task() {
        let tool = TaskOutput::default();
        assert_eq!(tool.throttle_check("t1"), None, "首次查看放行");
        let wait = tool.throttle_check("t1").expect("窗口内应被节流");
        assert!((1..=10).contains(&wait), "等待秒数在窗口内: {wait}");
        assert_eq!(tool.throttle_check("t2"), None, "不同任务不受牵连");
    }

    /// 已结束的任务报实际跑了多久：时长不随查看时间继续涨，也不再报
    /// 「最后输出多久前」
    #[test]
    fn finished_task_reports_how_long_it_ran() {
        let ran = human_elapsed(
            "2026-11-25T12:49:18+00:00",
            Some("2026-11-25T12:50:24+00:00"),
        );
        assert_eq!(ran.as_deref(), Some("1m06s"));
        assert_eq!(status_clock(true, ran.as_deref(), None), " · 运行了 1m06s");
    }

    /// 还在跑的任务：已运行多久，加上最后一次输出在多久前
    #[test]
    fn running_task_reports_elapsed_and_last_output() {
        assert_eq!(
            status_clock(false, Some("2m"), Some("30s")),
            " · 已运行 2m · 最后输出 30s 前"
        );
        assert_eq!(status_clock(false, Some("2m"), None), " · 已运行 2m");
    }
}
