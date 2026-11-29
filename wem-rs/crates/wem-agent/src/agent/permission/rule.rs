//! 规则解析与匹配
//!
//! 照搬 Claude Code permissionRuleParser.ts（解析）+ filesystem.ts matchingRuleForInput（匹配）。
//!
//! 两类匹配语义（按工具性质区分，由调用方 match_rule 选择）：
//! - 路径匹配（read_file/write/edit）：rule_content 是路径模式 → globset glob 匹配
//! - 命令匹配（shell_exec）：rule_content 是命令模式 → 前缀语义（prefix:*）或精确
//!
//! globset（ripgrep 同源）负责路径模式的高性能编译式匹配；
//! 命令前缀语义不适用 glob，用专门的 token 边界检查实现。

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use globset::Glob;

use serde::{Deserialize, Serialize};

// ─── 规则的词 ─────────────────────────────────────────────────

/// 规则行为 — allow / deny / ask
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Behavior {
    Allow,
    Deny,
    Ask,
}

/// 规则来源 — 决定优先级与落盘位置。优先级：Session > Folder > Global
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RuleSource {
    Global,
    Folder,
    Session,
}

impl RuleSource {
    pub fn priority(self) -> u8 {
        match self {
            Self::Global => 0,
            Self::Folder => 1,
            Self::Session => 2,
        }
    }
}

/// 规则值 — ToolName 或 ToolName(content)
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RuleValue {
    pub tool_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_content: Option<String>,
}

impl RuleValue {
    pub fn tool(name: impl Into<String>) -> Self {
        Self {
            tool_name: name.into(),
            rule_content: None,
        }
    }

    pub fn with_content(name: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            tool_name: name.into(),
            rule_content: Some(content.into()),
        }
    }
}

/// 一条完整规则
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionRule {
    pub source: RuleSource,
    pub behavior: Behavior,
    pub value: RuleValue,
}

// ─── 规则字符串解析（对照 permissionRuleValueFromString）────────

/// 解析 "ToolName" 或 "ToolName(content)" → RuleValue
///
/// - 无括号 / 括号不闭合 / 畸形 → tool-wide
/// - 空内容 Tool() 或单独通配 Tool(*) → tool-wide
/// - content 中的括号需转义（\( \)），反斜杠先转（\\）
///
/// 对照 permissionRuleValueFromString。
pub fn parse_rule(s: &str) -> RuleValue {
    let s = s.trim();
    match find_first_unescaped(s, b'(') {
        None => RuleValue::tool(s),
        Some(open) => {
            // 闭合括号须在末尾且在 open 之后
            let close = match find_last_unescaped(s, b')') {
                Some(c) if c > open && c == s.len() - 1 => c,
                _ => return RuleValue::tool(s),
            };
            let tool_name = s[..open].trim();
            if tool_name.is_empty() {
                return RuleValue::tool(s); // "(foo)" 畸形
            }
            let raw = &s[open + 1..close];
            // 空内容或单独通配 → tool-wide
            if raw.is_empty() || raw == "*" {
                return RuleValue::tool(tool_name);
            }
            RuleValue {
                tool_name: tool_name.to_string(),
                rule_content: Some(unescape(raw)),
            }
        }
    }
}

/// 反转义：先还原括号，再还原反斜杠（顺序与 escape 相反）
fn unescape(s: &str) -> String {
    s.replace("\\(", "(")
        .replace("\\)", ")")
        .replace("\\\\", "\\")
}

/// 找第一个未转义的目标字符（前面偶数个反斜杠）。
/// target 为 ASCII，在 UTF-8 中不会出现在多字节序列的续字节位置，字节索引安全。
fn find_first_unescaped(s: &str, target: u8) -> Option<usize> {
    let bytes = s.as_bytes();
    (0..bytes.len())
        .find(|&i| bytes[i] == target && preceding_backslashes(bytes, i).is_multiple_of(2))
}

/// 找最后一个未转义的目标字符
fn find_last_unescaped(s: &str, target: u8) -> Option<usize> {
    let bytes = s.as_bytes();
    (0..bytes.len())
        .rev()
        .find(|&i| bytes[i] == target && preceding_backslashes(bytes, i).is_multiple_of(2))
}

fn preceding_backslashes(bytes: &[u8], i: usize) -> usize {
    let mut n = 0;
    let mut j = i;
    while j > 0 && bytes[j - 1] == b'\\' {
        n += 1;
        j -= 1;
    }
    n
}

// ─── 路径匹配（globset）──────────────────────────────────────

/// 路径模式匹配 — 对照 matchingRuleForInput。
///
/// 工具事实和规则先分别按 working_dir 解析为绝对路径，再做词法规范化。
/// 因此文件夹规则 src/** 能匹配工具给出的 /work/src/a.rs，绝对规则也落在
/// 同一个路径工作空间；不依赖调用方碰巧传相对还是绝对形式。
///
/// pattern 支持 glob：src/**、*.ts、/abs/path、~/.wem/**。
/// 无效模式返回 false（fail-closed：匹配失败 → 不会误放行）。
pub fn path_matches(pattern: &str, path: &Path, working_dir: &Path) -> bool {
    let working_dir = absolute_workdir(working_dir);
    let path = resolve_in(&working_dir, path);
    let pattern = resolve_in(&working_dir, &expand_tilde(pattern));
    let pattern = if cfg!(windows) {
        pattern.to_string_lossy().replace('\\', "/")
    } else {
        pattern.to_string_lossy().into_owned()
    };
    let matcher = match Glob::new(&pattern) {
        Ok(g) => g.compile_matcher(),
        Err(_) => return false,
    };
    matcher.is_match(path)
}

fn expand_tilde(pattern: &str) -> PathBuf {
    if pattern == "~" {
        return super::config::home_dir().unwrap_or_else(|| PathBuf::from(pattern));
    }
    if let Some(rest) = pattern
        .strip_prefix("~/")
        .or_else(|| pattern.strip_prefix("~\\"))
        && let Some(home) = super::config::home_dir()
    {
        return home.join(rest);
    }
    PathBuf::from(pattern)
}

fn absolute_workdir(working_dir: &Path) -> PathBuf {
    let absolute = if working_dir.is_absolute() {
        working_dir.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(working_dir))
            .unwrap_or_else(|_| working_dir.to_path_buf())
    };
    normalize_lexical(&absolute)
}

fn resolve_in(working_dir: &Path, path: &Path) -> PathBuf {
    let resolved = if path.is_absolute() {
        path.to_path_buf()
    } else {
        working_dir.join(path)
    };
    normalize_lexical(&resolved)
}

/// 消除 . 与 ..，不访问文件系统。工具事实可能指向尚未创建的文件，
/// canonicalize 会失败；规则匹配必须对存在与不存在的目标采用同一种语义。
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut prefix = PathBuf::new();
    let mut parts: Vec<OsString> = Vec::new();
    let mut leading_parents = 0usize;

    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => prefix.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if parts.pop().is_none() && !path.is_absolute() {
                    leading_parents += 1;
                }
            }
            Component::Normal(part) => parts.push(part.to_os_string()),
        }
    }

    let mut out = prefix;
    for _ in 0..leading_parents {
        out.push("..");
    }
    for part in parts {
        out.push(part);
    }
    out
}

// ─── 命令匹配（前缀语义 + token 边界）─────────────────────────

/// 命令模式匹配 — 对照 Claude Code shellRuleMatching
///
/// 两种形式：
/// - prefix:* → 命令以 prefix 开头且 prefix 后为 token 边界（空格/Tab/行尾）
///   例：npm run:* 匹配 npm run dev，不匹配 npm runtime
/// - 其余 → 精确相等（忽略首尾空白）
pub fn command_matches(pattern: &str, command: &str) -> bool {
    if let Some(prefix) = pattern.strip_suffix(":*") {
        if command.trim() == prefix {
            return true;
        }
        if let Some(rest) = command.strip_prefix(prefix) {
            // prefix 后须为空白分隔符（token 边界），防止 npm run 误匹配 npm runtime
            return rest.starts_with(' ') || rest.starts_with('\t');
        }
        false
    } else {
        command.trim() == pattern.trim()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_tool_wide() {
        assert_eq!(parse_rule("Read").rule_content, None);
        assert_eq!(parse_rule("Bash()").rule_content, None);
        assert_eq!(parse_rule("Bash(*)").rule_content, None);
    }

    #[test]
    fn parse_content() {
        let v = parse_rule("Bash(npm install)");
        assert_eq!(v.tool_name, "Bash");
        assert_eq!(v.rule_content.as_deref(), Some("npm install"));
    }

    #[test]
    fn parse_escaped_parens() {
        let v = parse_rule(r#"Bash(python -c "print\(1\)")"#);
        assert_eq!(v.rule_content.as_deref(), Some(r#"python -c "print(1)""#));
    }

    #[test]
    fn command_prefix_boundary() {
        assert!(command_matches("npm run:*", "npm run dev"));
        assert!(command_matches("npm run:*", "npm run"));
        assert!(!command_matches("npm run:*", "npm runtime")); // token 边界
        assert!(command_matches("git status", "git status"));
        assert!(!command_matches("git status", "git statusx"));
    }

    #[test]
    fn path_glob() {
        let cwd = std::env::current_dir().unwrap();
        let ts = cwd.join("src").join("a").join("b.ts");
        assert!(path_matches("src/**/*.ts", &ts, &cwd));
        assert!(path_matches("*.env", Path::new(".env"), &cwd));
        assert!(!path_matches("*.env", Path::new("config.json"), &cwd));
        assert!(path_matches(
            cwd.join("src/**/*.ts").to_string_lossy().as_ref(),
            &ts,
            &cwd
        ));
    }

    #[test]
    fn tilde_paths_expand_to_home() {
        // 先钉住家目录：别的用例初始化测试根时才会改 USERPROFILE/HOME，
        // 这里读两次（断言用一次、展开时一次），中间被改掉就会前后不一致
        crate::tests::init_test_data_root();
        let Some(home) = super::super::config::home_dir() else {
            return;
        };
        let target = home.join(".wem").join("permissions.json");
        assert!(path_matches(
            "~/.wem/*.json",
            &target,
            std::env::current_dir().unwrap().as_path()
        ));
    }
}
