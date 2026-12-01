//! 一批工具调用的整形：模型返回的调用先在这里变成可执行的（名字规范化、结构
//! 校验），执行完的结果再在这里回正（按调用序排列、加总超预算时落盘）。
//! 进出的形状 PendingToolCall 与批宽 MAX_TOOL_CONCURRENCY 住在这里：循环本体
//! 产出它们，工具闸门消费它们。

use std::collections::HashMap;

use crate::agent::tools::AgentToolSet;
use crate::agent::tools::result::{SPILL_PREVIEW_CHARS, tool_message_budget};

use super::tool_gate::ToolCallOutcome;

/// 同一批工具调用中，并发执行（只读批）的最大并行度；也是结果批预算的批宽
///（一封消息里可能出现的 tool_result 条数上限）
pub(crate) const MAX_TOOL_CONCURRENCY: usize = 8;

/// LLM 返回的待执行工具调用
pub(crate) struct PendingToolCall {
    pub(crate) id: String,        // tool_use_id，用于将工具结果与调用配对
    pub(crate) name: String,      // 工具名称
    pub(crate) args_json: String, // 工具参数的 JSON 字符串（可能跨多个 delta 片段拼接）
    /// 名字兼容层的说明（模型写的是别名/拼写差异，入口已映射到规范名）。
    /// 执行结束后随结果回灌，让模型下一轮直接用对名字
    pub(crate) name_note: Option<String>,
}

// ─── 进：模型返回的一批调用 ───────────────────────────────────

/// 模型写的工具名有出入时（read、bash、FileRead 这类别名或拼写差异）换成规范名。
/// 映射后的名字进历史、进权限判定、进执行，下游只见规范名；说明随调用携带，
/// 执行后回灌给模型
pub(super) fn canonicalize_tool_names(
    tool_calls: &mut [PendingToolCall],
    tool_set: Option<&AgentToolSet>,
) {
    let Some(set) = tool_set else {
        return;
    };
    let names: Vec<String> = set.defs().iter().map(|def| def.name.clone()).collect();
    for call in tool_calls {
        if let Some((canonical, note)) =
            crate::agent::tools::args::resolve_tool_name(&call.name, &names)
        {
            call.name = canonical;
            call.name_note = note;
        }
    }
}

/// 只筛结构上无法执行的调用：参数必须是完整 JSON 对象。
/// 参数合法但工具语义失败（路径不存在、补丁冲突等）仍走正常结果回传。
pub(super) fn malformed_tool_calls(tool_calls: &[PendingToolCall]) -> Vec<String> {
    tool_calls
        .iter()
        .filter_map(
            |call| match crate::agent::tools::args::parse(&call.args_json) {
                Ok(parsed) if parsed.value.is_object() => None,
                Ok(_) => Some(format!("{}: 参数不是 JSON 对象", call.name)),
                Err(error) => Some(format!("{}: {error}", call.name)),
            },
        )
        .collect()
}

// ─── 出：一批结果回灌 ─────────────────────────────────────────

/// 每个结果对应的调用名，按结果顺序对齐（统计用）。找不到调用的记 unknown
pub(super) fn call_names<'a>(
    results: &[ToolCallOutcome],
    calls: &'a [PendingToolCall],
) -> Vec<&'a str> {
    results
        .iter()
        .map(|outcome| {
            calls
                .iter()
                .find(|call| call.id == outcome.id)
                .map_or("unknown", |call| call.name.as_str())
        })
        .collect()
}

/// 按 tool_use 顺序重排工具执行结果（Anthropic 协议：tool_result 必须与 tool_use 同序）。
/// execute_tools 并发执行（buffer_unordered）返回完成序，此处按调用序（tool_calls）回正。
/// 个别缺失的结果（异常路径）追加在尾部，不丢弃。
pub(super) fn reorder_tool_results(
    mut results: Vec<ToolCallOutcome>,
    tool_calls: &[PendingToolCall],
) -> Vec<ToolCallOutcome> {
    let mut by_id: HashMap<String, ToolCallOutcome> =
        results.drain(..).map(|o| (o.id.clone(), o)).collect();
    let mut ordered: Vec<ToolCallOutcome> = tool_calls
        .iter()
        .filter_map(|tc| by_id.remove(&tc.id))
        .collect();
    ordered.extend(by_id.into_values());
    ordered
}

/// 一批结果加总超出批预算时，超出项改为短预览 + 全文路径；
/// 已是落盘产物的结果和短结果保留正文
pub(super) async fn enforce_batch_budget(
    mut results: Vec<ToolCallOutcome>,
    session_id: &str,
    spillable: &[bool],
    context_budget: u32,
) -> Vec<ToolCallOutcome> {
    let lengths = results
        .iter()
        .map(|outcome| outcome.result.content.chars().count())
        .collect::<Vec<_>>();
    // 额度按批宽（并发上限）算：出口侧按消息里实际条数算同一个式子，批宽是
    // 一封消息里可能出现的条数上限，两者不会互相切对方的正文
    let budget = tool_message_budget(context_budget, MAX_TOOL_CONCURRENCY);
    let plan = batch_spill_plan(&lengths, spillable, budget);
    for (outcome, preview) in results.iter_mut().zip(plan) {
        if let Some(preview_chars) = preview {
            outcome
                .result
                .spill_with_preview(session_id, preview_chars)
                .await;
        }
    }
    results
}

/// 逐条分配批预算：放得下的留正文，放不下的只留预览，预览也计入已用额度
///（后面的条目据此再算）
fn batch_spill_plan(lengths: &[usize], spillable: &[bool], budget: usize) -> Vec<Option<usize>> {
    debug_assert_eq!(lengths.len(), spillable.len());
    let mut used = 0usize;
    lengths
        .iter()
        .zip(spillable)
        .map(|(length, spillable)| {
            let remaining = budget.saturating_sub(used);
            if !spillable || *length <= remaining {
                used += *length;
                None
            } else {
                let preview = remaining.min(SPILL_PREVIEW_CHARS);
                used += preview;
                Some(preview)
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_TOOL_CONCURRENCY, PendingToolCall, SPILL_PREVIEW_CHARS, batch_spill_plan,
        malformed_tool_calls,
    };
    use crate::agent::tools::result::{spill_limit_chars, tool_message_budget};

    #[test]
    fn batch_spill_plan_accounts_for_shrunk_previews() {
        assert_eq!(
            batch_spill_plan(&[150_000, 100_000, 1_000], &[true, true, true], 200_000),
            vec![None, Some(SPILL_PREVIEW_CHARS), None]
        );
        assert_eq!(
            batch_spill_plan(&[199_000, 5_000], &[true, true], 200_000),
            vec![None, Some(1_000)]
        );
        assert_eq!(
            batch_spill_plan(&[150_000, 100_000], &[true, false], 200_000),
            vec![None, None]
        );
    }

    /// 批闸门与出口闸门同一个式子（tool_message_budget）：一批各自正好贴着单条
    /// 阈值的结果，批闸门一个都不落盘——出口按消息里实际条数算出同一个额度，
    /// 也就不会把它们切开（见 metering/validate 的
    /// a_batch_at_the_single_result_limit_ships_whole）
    #[test]
    fn batch_keeps_a_full_width_batch_of_threshold_sized_results() {
        assert_eq!(
            tool_message_budget(200_000, MAX_TOOL_CONCURRENCY),
            40_000 * MAX_TOOL_CONCURRENCY
        );
        // 小窗口按落盘阈值的下限折算（32k 窗口的比例值比下限还小）
        assert_eq!(
            tool_message_budget(32_000, MAX_TOOL_CONCURRENCY),
            20_000 * MAX_TOOL_CONCURRENCY
        );

        let lengths = vec![spill_limit_chars(200_000); MAX_TOOL_CONCURRENCY];
        assert_eq!(
            batch_spill_plan(
                &lengths,
                &[true; MAX_TOOL_CONCURRENCY],
                tool_message_budget(200_000, MAX_TOOL_CONCURRENCY)
            ),
            vec![None; MAX_TOOL_CONCURRENCY]
        );
    }

    #[test]
    fn malformed_tool_calls_only_include_incomplete_or_non_object_arguments() {
        let call = |name: &str, args_json: &str| PendingToolCall {
            id: name.into(),
            name: name.into(),
            args_json: args_json.into(),
            name_note: None,
        };
        let calls = vec![
            call("valid", r#"{"path":"a.rs"}"#),
            call("empty", ""),
            call("truncated", r#"{"path":"#),
            call("array", "[1,2]"),
        ];

        let malformed = malformed_tool_calls(&calls);

        assert_eq!(malformed.len(), 2, "{malformed:?}");
        assert!(malformed[0].starts_with("truncated:"));
        assert!(malformed[1].starts_with("array: 参数不是 JSON 对象"));
    }
}
