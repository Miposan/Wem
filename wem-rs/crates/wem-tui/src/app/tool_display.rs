//! 工具展示语义 —— 工具在界面上长什么样，只在这里定义
//!
//! 工具的「展示语义」（是不是探索类、动词怎么随时态变、哪个参数是关键）
//! 此前散在四处硬编码：分组谓词、动词表、shell 特判、参数键优先级，加上
//! 两份重叠的参数键列表。新增一个工具要人肉对齐四处，漏一处的表现是卡片
//! 样子不一致；而没进动词表的工具连名字都丢了——屏幕上是「Ran (x)」，
//! 看不出是哪个工具（web_search / task_* 都在此列）。
//!
//! 现在收成一张表：新工具加一行，分组、动词、关键参数随之派生。**表外工具
//! 走回退：显示工具名本身 + 通用动词**——宁可朴素，不可丢信息。
//!
//! 表在 app 侧（app 不依赖 ui；ui 与 app 都从这里取，方向单一）。

/// 一个工具的展示定义
pub struct ToolDisplay {
    /// 探索类：只读的信息收集动作（读文件 / 搜内容 / 列文件 / 抓网页）。
    /// 相邻的探索类调用合并成一组——它们本来就是同一件事的不同手段，
    /// 逐个占一张卡只是把屏占满。执行类与写入类不成组：折成「×2」会把
    /// 「在跑什么 / 改了哪个文件」藏起来
    pub explore: bool,
    /// 改动类：结果是 diff / 整文件，卡片默认展开并逐行着色
    pub edit: bool,
    /// 命令执行类：标题用模型给的一句话说明打头，命令另起一行
    pub shell: bool,
    /// 动词（进行时, 完成时）——参考产品都用时态表达「在跑 / 跑完了」。
    /// 完成时那一格同时是组内条目的说法（`Read a.rs`）
    pub verb: (&'static str, &'static str),
    /// 关键参数键（按序取第一个命中的）：卡片摘要与审批卡共用同一份
    pub key_args: &'static [&'static str],
}

const FILE_READ: ToolDisplay = ToolDisplay {
    explore: true,
    edit: false,
    shell: false,
    verb: ("Reading", "Read"),
    // files 是批量形态（数组）：key_arg 取首项的 path
    key_args: &["files", "path", "file_path"],
};
const FILE_WRITE: ToolDisplay = ToolDisplay {
    explore: false,
    edit: true,
    shell: false,
    verb: ("Writing", "Wrote"),
    key_args: &["path", "file_path"],
};
const APPLY_PATCH: ToolDisplay = ToolDisplay {
    explore: false,
    edit: true,
    shell: false,
    verb: ("Editing", "Edited"),
    // patch 兜底：只有补丁体没有路径参数时，审批卡仍看得到改动的头部
    key_args: &["path", "file_path", "patch"],
};
const GREP: ToolDisplay = ToolDisplay {
    explore: true,
    edit: false,
    shell: false,
    verb: ("Searching", "Searched"),
    key_args: &["pattern", "query"],
};
const GLOB: ToolDisplay = ToolDisplay {
    explore: true,
    edit: false,
    shell: false,
    verb: ("Listing", "Listed"),
    key_args: &["pattern"],
};
const WEB_FETCH: ToolDisplay = ToolDisplay {
    explore: true,
    edit: false,
    shell: false,
    verb: ("Fetching", "Fetched"),
    key_args: &["url"],
};
const WEB_SEARCH: ToolDisplay = ToolDisplay {
    explore: true,
    edit: false,
    shell: false,
    verb: ("Searching the web", "Searched the web"),
    key_args: &["query"],
};
const SHELL_EXEC: ToolDisplay = ToolDisplay {
    explore: false,
    edit: false,
    shell: true,
    verb: ("Running", "Ran"),
    key_args: &["command"],
};
const CURRENT_TIME: ToolDisplay = ToolDisplay {
    explore: false,
    edit: false,
    shell: false,
    verb: ("Checking the time", "Checked the time"),
    key_args: &[],
};
const TIMER: ToolDisplay = ToolDisplay {
    explore: false,
    edit: false,
    shell: false,
    verb: ("Setting timer", "Scheduled wake-up"),
    // 取 note 而不是 after_secs：key_arg 只取字符串参数，数字会让卡片退回
    // 整段 JSON；「为什么唤醒」也比「多少秒」更值得占标题，时长由结果行
    //（「设定 240s 后唤醒」）给出
    key_args: &["note"],
};
const AGENT_LIST: ToolDisplay = ToolDisplay {
    explore: false,
    edit: false,
    shell: false,
    verb: ("Listing agents", "Listed agents"),
    key_args: &[],
};
const TASK_LIST: ToolDisplay = ToolDisplay {
    explore: false,
    edit: false,
    shell: false,
    verb: ("Listing tasks", "Listed tasks"),
    key_args: &[],
};
const TASK_OUTPUT: ToolDisplay = ToolDisplay {
    explore: false,
    edit: false,
    shell: false,
    verb: ("Reading task output", "Read task output"),
    key_args: &["task_ids", "task_id"],
};
const TASK_TERMINATE: ToolDisplay = ToolDisplay {
    explore: false,
    edit: false,
    shell: false,
    verb: ("Stopping task", "Stopped task"),
    key_args: &["task_id"],
};
const HISTORY_SEARCH: ToolDisplay = ToolDisplay {
    explore: true,
    edit: false,
    shell: false,
    verb: ("Searching history", "Searched history"),
    key_args: &["query"],
};
const APP_LIST: ToolDisplay = ToolDisplay {
    explore: false,
    edit: false,
    shell: false,
    verb: ("Listing apps", "Listed apps"),
    key_args: &[],
};
const APP_GET: ToolDisplay = ToolDisplay {
    explore: false,
    edit: false,
    shell: false,
    verb: ("Inspecting app", "Inspected app"),
    key_args: &["app_id"],
};
const ASK_USER: ToolDisplay = ToolDisplay {
    explore: false,
    edit: false,
    shell: false,
    verb: ("Asking", "Asked"),
    key_args: &[],
};

/// 已知工具的展示表。新增工具在这里加一行；漏了也不丢信息（回退显示工具名）
pub fn display_of(name: &str) -> Option<&'static ToolDisplay> {
    match name {
        "file_read" => Some(&FILE_READ),
        "file_write" => Some(&FILE_WRITE),
        "apply_patch" => Some(&APPLY_PATCH),
        "grep" => Some(&GREP),
        "glob" => Some(&GLOB),
        "web_fetch" => Some(&WEB_FETCH),
        "web_search" => Some(&WEB_SEARCH),
        "shell_exec" => Some(&SHELL_EXEC),
        "current_time" => Some(&CURRENT_TIME),
        "timer" => Some(&TIMER),
        "agent_list" => Some(&AGENT_LIST),
        "task_list" => Some(&TASK_LIST),
        "task_output" => Some(&TASK_OUTPUT),
        "task_terminate" => Some(&TASK_TERMINATE),
        "history_search" => Some(&HISTORY_SEARCH),
        "app_list" => Some(&APP_LIST),
        "app_get" => Some(&APP_GET),
        "ask_user" => Some(&ASK_USER),
        _ => None,
    }
}

/// 表里有没有这个工具。没有时调用方要把工具名显示出来
///（动词取通用值，光看「Ran」看不出是哪个工具）
pub fn is_known(name: &str) -> bool {
    display_of(name).is_some()
}

/// 改动类工具（结果是 diff / 整文件）
pub fn is_edit_tool(name: &str) -> bool {
    display_of(name).is_some_and(|d| d.edit)
}

/// 探索类工具（只读信息收集；相邻连续调用合并成一组）
pub fn is_explore_tool(name: &str) -> bool {
    display_of(name).is_some_and(|d| d.explore)
}

/// 命令执行类工具（标题用一句话说明打头、命令另起一行）
pub fn is_shell_tool(name: &str) -> bool {
    display_of(name).is_some_and(|d| d.shell)
}

/// 展示动词：进行时 / 完成时。表外工具取通用 Running/Ran——
/// 调用方此时要同时显示工具名，否则标题没有任何信息量
pub fn tool_verb(name: &str, running: bool) -> &'static str {
    let verb = display_of(name)
        .map(|d| d.verb)
        .unwrap_or(("Running", "Ran"));
    if running { verb.0 } else { verb.1 }
}

/// 卡片标题动词（按状态）：失败一律 Failed——「Ran」会把报错读成跑成功
///（用户实拍：未知工具的报错显示成「Ran read …」）
pub fn tool_verb_for(name: &str, status: super::chat::ToolCallStatus) -> &'static str {
    match status {
        super::chat::ToolCallStatus::Running => tool_verb(name, true),
        super::chat::ToolCallStatus::Done => tool_verb(name, false),
        super::chat::ToolCallStatus::Error => "Failed",
    }
}

/// 关键参数（键 + 值）：按表的 key_args 顺序取第一个命中的字符串值。
/// 卡片摘要与审批卡共用——两份各自列键的写法会漂移。
/// 批量工具（file_read 的 files、task_output 的 task_ids）取首项：标题显示
/// 一个具体目标，数量与完整参数在卡片正文里
pub fn key_arg<'a>(name: &str, args: &'a serde_json::Value) -> Option<(&'static str, &'a str)> {
    let keys = display_of(name)?.key_args;
    let obj = args.as_object()?;
    for key in keys {
        if let Some(v) = obj.get(*key).and_then(|v| v.as_str()) {
            return Some((key, v));
        }
        if let Some(first) = obj
            .get(*key)
            .and_then(|v| v.as_array())
            .and_then(|list| list.first())
        {
            if let Some(v) = first.as_str() {
                return Some((key, v));
            }
            if let Some(v) = first.get("path").and_then(|v| v.as_str()) {
                return Some((key, v));
            }
        }
    }
    None
}

/// 关键参数的显示标签（审批卡用）。未知键回退「参数」，不空着
pub fn key_arg_label(key: &str) -> &'static str {
    match key {
        "command" => "命令",
        "path" | "file_path" | "files" => "路径",
        "patch" => "补丁",
        "query" => "查询",
        "pattern" => "模式",
        "url" => "地址",
        "task_id" | "task_ids" => "任务",
        _ => "参数",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 表驱动：探索 / 编辑 / 命令三个谓词都从同一张表派生
    #[test]
    fn predicates_come_from_one_table() {
        assert!(is_explore_tool("file_read"));
        assert!(is_explore_tool("grep"), "读和搜是同类，一起成组");
        assert!(!is_explore_tool("shell_exec"), "命令不成组");
        assert!(is_edit_tool("apply_patch"));
        assert!(is_edit_tool("file_write"));
        assert!(!is_edit_tool("file_read"));
        assert!(is_shell_tool("shell_exec"));
    }

    /// 表外工具：动词走通用值，但 is_known 为假——调用方据此补工具名，
    /// 不再出现「Ran (x)」这种看不出是哪个工具的标题
    #[test]
    fn unknown_tools_fall_back_but_stay_identifiable() {
        assert!(!is_known("some_new_tool"));
        assert_eq!(tool_verb("some_new_tool", true), "Running");
        assert_eq!(tool_verb("some_new_tool", false), "Ran");
        assert!(is_known("web_search"), "真实存在的工具在表里");
    }

    /// 关键参数按表序取第一个命中；两份列表合一后审批卡与摘要口径一致
    #[test]
    fn key_arg_follows_table_order() {
        let args = serde_json::json!({"path": "a.rs", "command": "rm"});
        assert_eq!(key_arg("file_read", &args), Some(("path", "a.rs")));
        assert_eq!(key_arg("shell_exec", &args), Some(("command", "rm")));
        assert_eq!(key_arg("current_time", &args), None, "无关键参数的工具");
        assert_eq!(key_arg("unknown", &args), None, "表外工具");
    }
}
