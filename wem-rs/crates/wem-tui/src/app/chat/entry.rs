//! 对话条目的形状：条目类型、工具卡分组判定、参数摘要与未知结果收尾。

use std::cell::OnceCell;
use std::sync::Arc;

use crate::ui::markdown::ParsedMarkdown;

use crate::app::tool_display::{is_edit_tool, key_arg};

/// 对话条目（对齐 TUI 的 ChatEntry）
#[derive(Debug, Clone)]
pub enum ChatEntry {
    UserMessage {
        text: String,
    },
    AssistantText {
        text: String,
        thinking: Option<String>,
        #[allow(clippy::type_complexity)]
        parsed: OnceCell<Arc<ParsedMarkdown>>,
    },
    ToolCard {
        id: String,
        name: String,
        args_summary: String,
        status: ToolCallStatus,
        result: Option<String>,
        /// 工具自报的界面摘要（ToolCallEnd 事件携带；历史重建的卡为 None，
        /// 渲染退回按工具名计算）
        summary: Option<String>,
        /// 执行中的进度行（ToolProgress 事件；终态清空）——
        /// 「编译 50%」「端口就绪」这类，卡内展示不再走消息流
        progress: Option<String>,
        /// 开始时刻（执行中的卡片显示已耗时；历史重建的卡片用占位值，不显示）
        started: std::time::Instant,
        /// 终态耗时（started → 结束）；运行中为 None，由 started 现算。
        /// 历史重建的卡没有真实时长，也是 None——完成态本来就不报耗时
        duration: Option<std::time::Duration>,
    },
    SystemInfo {
        text: String,
    },
    Error {
        text: String,
    },
    /// 子 agent 进度卡（主对话里的一行树形摘要；派发时创建、事件流原地
    /// 更新、落定转完成态——取代此前的「已派发/已结束」两条提示条）
    SubAgentCard {
        id: String,
        /// 标题：派发名优先、任务首行兜底（渲染按剩余宽度截断，不折行）
        title: String,
        done: bool,
        failed: bool,
        tool_count: u32,
        /// 最近动作（运行中显示；落定清空）
        last_action: String,
        started: std::time::Instant,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum ToolCallStatus {
    Running,
    Done,
    Error,
}

/// idx 处的卡所属的「批」：相邻（中间无其他条目）、数量 ≥2 的一串工具卡。
/// 返回 (组首 idx, 组长)；不成组返回 None。渲染（组头 + 成员）和点击
/// （toggle 整批）共用，保证两边对「谁是组首」判断一致。
///
/// 一次助手回复常连着十几次工具调用（读 → 搜 → 改 → 跑），逐张成卡就是一屏
/// 结构相同的行，对话本身被顶出视野。整批折成一行组头（🛠 7 次工具 ·
/// 全部完成）：安静优先，异常（失败计数 / 运行中）才跳出来
pub(crate) fn tool_group_at(entries: &[ChatEntry], idx: usize) -> Option<(usize, usize)> {
    if !is_tool_card(entries.get(idx)?) {
        return None;
    }
    let mut start = idx;
    while start > 0 && is_tool_card(&entries[start - 1]) {
        start -= 1;
    }
    let mut end = idx;
    while entries.get(end + 1).is_some_and(is_tool_card) {
        end += 1;
    }
    let len = end - start + 1;
    (len >= 2).then_some((start, len))
}

/// 这张条目是不是工具卡（相邻的一串工具卡成一批）
fn is_tool_card(entry: &ChatEntry) -> bool {
    matches!(entry, ChatEntry::ToolCard { .. })
}

/// 单趟算出每个 entry 所属的批（渲染整份列表时用）。逐个条目调
/// tool_group_at 是 O(N²)：一组 N 张卡会被算 N 次，每次还向两侧扫一遍。
/// 语义与 tool_group_at 必须一致——有测试盯着两者
pub fn tool_groups(entries: &[ChatEntry]) -> Vec<Option<(usize, usize)>> {
    let mut out: Vec<Option<(usize, usize)>> = vec![None; entries.len()];
    let mut i = 0;
    while i < entries.len() {
        // 非工具条目逐条可见，不并批
        if !is_tool_card(&entries[i]) {
            i += 1;
            continue;
        }
        let mut j = i;
        while entries.get(j + 1).is_some_and(is_tool_card) {
            j += 1;
        }
        let len = j - i + 1;
        if len >= 2 {
            for slot in out.iter_mut().take(j + 1).skip(i) {
                *slot = Some((i, len));
            }
        }
        i = j + 1;
    }
    out
}

/// thinking 展开集合的键：已完成 thinking 挂在条目下标上，流式 thinking（还不是
/// 正式 entry）用 Streaming 单列。两者共用同一套「默认折叠 / 手动展开」的
/// 规则，但键类型把「这条思考是谁的」说清楚，不借哨兵下标冒充
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThinkingKey {
    Entry(usize),
    Streaming,
}
/// 工具组是否编辑类（看组内任意一张卡的工具名）：渲染与点击翻转共用
pub fn group_is_edit(entries: &[ChatEntry], start: usize, len: usize) -> bool {
    entries[start..(start + len).min(entries.len())]
        .iter()
        .any(|e| matches!(e, ChatEntry::ToolCard { name, .. } if is_edit_tool(name)))
}
/// JSON 参数 → "key: value" 摘要（工具卡片显示，非原始 JSON）
/// 模型给用户看的一句话说明（参数里的 `description`，shell 类工具带）。
/// 实时路径由工具自报的 summary 带上来；历史重建的卡没有事件摘要，
/// 从这里补——否则恢复之后同一张卡显示的是裸命令，与实时不一致
pub fn args_description(args: &serde_json::Value) -> Option<String> {
    args.get("description")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// 工具调用参数的展示摘要：按工具展示表取最有信息量的那个键（命令 / 路径 /
/// 查询…），取不到再退回整个 JSON。**实时投影与恢复会话重建共用这一份**——
/// 两套写法会让同一张卡在恢复前后显示成两个样子
pub fn summarize_args(name: &str, args: &serde_json::Value) -> String {
    // 模型偶发发 null args（协议异常）：摘要显示空，不让 "(null)" 上屏
    if args.is_null() {
        return String::new();
    }
    // apply_patch 的关键参数是整段补丁正文：标题里放 `*** Begin Patch` 没有
    // 信息量，换成「改了什么」的摘要（单文件给路径，多文件给数量）
    if name == "apply_patch"
        && let Some(patch) = args.get("patch").and_then(|v| v.as_str())
    {
        return crate::ui::base::text::truncate_width(&patch_digest(patch), 60);
    }
    // 关键参数键来自工具展示表（与审批卡同一份，键序只有一处定义）
    if let Some((_, v)) = key_arg(name, args) {
        return crate::ui::base::text::truncate_width(v, 60);
    }
    crate::ui::base::text::truncate_width(&args.to_string(), 60)
}

/// 补丁摘要：目标文件数——单文件给路径（读起来知道改了哪儿），多文件给
/// 「N files」（一补丁改多处时列全路径反而糊成一片）
fn patch_digest(patch: &str) -> String {
    const TAGS: [&str; 3] = ["*** Update File: ", "*** Add File: ", "*** Delete File: "];
    let files: Vec<&str> = patch
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            TAGS.iter().find_map(|tag| line.strip_prefix(tag))
        })
        .collect();
    match files.as_slice() {
        [] => String::new(),
        [only] => only.trim().to_string(),
        many => format!("{} files", many.len()),
    }
}

/// apply_patch 标题摘要：单文件给路径、多文件给数量——不再把补丁头
/// （`*** Begin Patch *** Update File: ...`）当摘要展示
#[test]
fn apply_patch_args_summary_is_file_digest() {
    let one = serde_json::json!({
        "patch": "*** Begin Patch\n*** Update File: src/run.rs\n@@\n-a\n+b\n*** End Patch"
    });
    assert_eq!(summarize_args("apply_patch", &one), "src/run.rs");
    let two = serde_json::json!({
        "patch": "*** Begin Patch\n*** Update File: a.rs\n*** Add File: b.rs\n*** End Patch"
    });
    assert_eq!(summarize_args("apply_patch", &two), "2 files");
}

/// timer 的标题摘要取 note（为什么唤醒），不是数字参数、也不是整段 JSON
#[test]
fn timer_args_summary_is_note_not_json() {
    let args = serde_json::json!({"after_secs": 240, "note": "读测试结果，绿了就提交"});
    assert_eq!(summarize_args("timer", &args), "读测试结果，绿了就提交");
}
// ─── 未收到结果的工具卡收尾 ──────────────────────────────────

/// 把仍处于 Running 的工具卡标成 Error 并写入原因——结果未知不能标成功
///（用户实拍：报错显示成「Ran …」、未知结果显示成 ✓）。实时落定
///（ChatState::settle_stuck_tools）与历史重建（构造 ChatState 之前只有
/// entries）共用这一份实现，避免两处出现两种结论
pub(crate) fn settle_stuck_entries(entries: &mut [ChatEntry], reason: &str) {
    for entry in entries.iter_mut() {
        if let ChatEntry::ToolCard {
            status,
            result,
            progress,
            ..
        } = entry
            && *status == ToolCallStatus::Running
        {
            *status = ToolCallStatus::Error;
            *progress = None;
            result.get_or_insert_with(|| reason.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(name: &str) -> ChatEntry {
        ChatEntry::ToolCard {
            id: String::new(),
            name: name.into(),
            args_summary: String::new(),
            status: ToolCallStatus::Done,
            result: None,
            summary: None,
            progress: None,
            started: std::time::Instant::now(),
            duration: None,
        }
    }

    /// 相邻的工具卡成一批（读 / 搜 / 命令 / 写入一视同仁）：一次回复里的
    /// 十几次调用折成一行组头才谈得上安静。中间夹一条非工具条目就断开
    #[test]
    fn tool_group_at_batches_adjacent_tool_cards() {
        let entries = vec![
            card("read_file"),
            card("read_file"),
            card("read_file"),
            ChatEntry::SystemInfo {
                text: "打断".into(),
            },
            card("read_file"),
            card("shell_exec"),
        ];
        // 三连：任意位置问都得到同一组 (0, 3)
        assert_eq!(tool_group_at(&entries, 0), Some((0, 3)));
        assert_eq!(tool_group_at(&entries, 2), Some((0, 3)));
        // 被打断之后：读 + 命令仍是一批（跨工具名）
        assert_eq!(tool_group_at(&entries, 4), Some((4, 2)));
        assert_eq!(tool_group_at(&entries, 5), Some((4, 2)));
        // 非工具条目：None
        assert_eq!(tool_group_at(&entries, 3), None);
    }

    /// 单张卡不套组：组头只在 ≥2 张时出现（一张卡折成「🛠 1 次工具」是纯噪声）
    #[test]
    fn single_tool_card_is_not_a_group() {
        let entries = vec![
            ChatEntry::UserMessage { text: "hi".into() },
            card("shell_exec"),
            ChatEntry::SystemInfo {
                text: "note".into(),
            },
            card("apply_patch"),
        ];
        for i in [1, 3] {
            assert_eq!(tool_group_at(&entries, i), None, "第 {i} 条是孤卡，不成批");
        }
    }

    #[test]
    fn tool_group_at_finds_middle_group_start() {
        let entries = vec![
            ChatEntry::UserMessage { text: "hi".into() },
            card("grep"),
            card("grep"),
        ];
        assert_eq!(tool_group_at(&entries, 1), Some((1, 2)));
        assert_eq!(tool_group_at(&entries, 2), Some((1, 2)));
    }
    /// 参数里的「一句话说明」：给用户看的，空白等于没给
    #[test]
    fn args_description_reads_model_note() {
        let with = serde_json::json!({"command": "cargo test", "description": " 跑一遍测试 "});
        assert_eq!(args_description(&with).as_deref(), Some("跑一遍测试"));
        let blank = serde_json::json!({"command": "ls", "description": "   "});
        assert_eq!(args_description(&blank), None, "空白说明等于没给");
        assert_eq!(
            args_description(&serde_json::json!({"command": "ls"})),
            None
        );
    }
    /// 单趟的 tool_groups 与逐条问的 tool_group_at 必须同解——渲染走前者、
    /// 点击走后者，两处对「谁是组首」判断不一致就会出现点开一张卡、另一处
    /// 不认的情况
    #[test]
    fn tool_groups_matches_tool_group_at() {
        let entries = vec![
            ChatEntry::UserMessage { text: "hi".into() },
            card("grep"),
            card("grep"),
            ChatEntry::SystemInfo {
                text: "打断".into(),
            },
            card("read_file"),
            card("read_file"),
            card("read_file"),
            card("grep"),
        ];
        let groups = tool_groups(&entries);
        assert_eq!(groups.len(), entries.len());
        for (i, group) in groups.iter().enumerate() {
            assert_eq!(*group, tool_group_at(&entries, i), "第 {i} 条不一致");
        }
    }
}
