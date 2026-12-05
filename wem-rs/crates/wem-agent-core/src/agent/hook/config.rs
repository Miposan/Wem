//! Hook 配置 — 内核要用的那一条，以及这次调用轮不轮得到它

use super::event::HookEvent;

/// 单条 Hook 配置（内核要用的那一份；配置文件形状在 wem-protocol 的 settings/hooks）
#[derive(Debug, Clone)]
pub struct HookConfig {
    pub event: HookEvent,
    /// 要执行的命令（stdin 收 JSON payload）
    pub command: String,
    /// 工具名匹配（PreToolUse/PostToolUse 用，如 "shell_exec"、"file_*"），None = 全部
    pub matcher: Option<String>,
}

impl HookConfig {
    /// 这次轮不轮得到它：两边都有名字才比 glob；事件不带工具名（Stop）时不过滤
    pub fn matches(&self, tool_name: Option<&str>) -> bool {
        match (&self.matcher, tool_name) {
            (Some(pattern), Some(name)) => glob_match(pattern, name),
            _ => true,
        }
    }
}

/// glob 匹配（matcher 用）：整名锚定——"file_*" 匹配 "file_read" 不匹配
/// "read_file"；要按子串匹配写 "*file*"
fn glob_match(pattern: &str, s: &str) -> bool {
    globset::Glob::new(pattern)
        .ok()
        .map(|g| g.compile_matcher().is_match(s))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_matcher(matcher: Option<&str>) -> HookConfig {
        HookConfig {
            event: HookEvent::PreToolUse,
            command: String::new(),
            matcher: matcher.map(str::to_string),
        }
    }

    /// matcher 的三条规则：没有 matcher 全匹配；有 matcher 只按 glob 比工具名；
    /// 事件不带工具名（Stop）时不按工具名过滤
    #[test]
    fn matcher_filters_by_tool_name_only_when_both_sides_have_one() {
        assert!(with_matcher(None).matches(Some("read_file")));
        assert!(with_matcher(None).matches(None));
        let files = with_matcher(Some("file_*"));
        assert!(files.matches(Some("file_read")));
        assert!(
            !files.matches(Some("read_file")),
            "glob 整名锚定，不按子串匹配"
        );
        assert!(with_matcher(Some("*file*")).matches(Some("read_file")));
        assert!(
            files.matches(None),
            "Stop 事件没有工具名，带 matcher 的也跑"
        );
    }
}
