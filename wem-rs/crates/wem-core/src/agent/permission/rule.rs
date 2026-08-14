//! 规则解析与匹配
//!
//! 照搬 Claude Code `permissionRuleParser.ts`（解析）+ `filesystem.ts matchingRuleForInput`（匹配）。
//!
//! 两类匹配语义（按工具性质区分，由调用方 `match_rule` 选择）：
//! - **路径匹配**（file_read/write/edit）：rule_content 是路径模式 → globset glob 匹配
//! - **命令匹配**（shell_exec）：rule_content 是命令模式 → 前缀语义（`prefix:*`）或精确
//!
//! globset（ripgrep 同源）负责路径模式的高性能编译式匹配；
//! 命令前缀语义不适用 glob，用专门的 token 边界检查实现。

use std::path::Path;

use globset::Glob;

use wem_protocol::permission::RuleValue;

// ─── 规则字符串解析（对照 permissionRuleValueFromString）────────

/// 解析 `"ToolName"` 或 `"ToolName(content)"` → `RuleValue`
///
/// - 无括号 / 括号不闭合 / 畸形 → tool-wide
/// - 空内容 `Tool()` 或单独通配 `Tool(*)` → tool-wide
/// - content 中的括号需转义（`\(` `\)`），反斜杠先转（`\\`）
///
/// 对照 `permissionRuleValueFromString`。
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

/// `RuleValue` → 字符串（转义括号）。对照 `permissionRuleValueToString`。
pub fn rule_to_string(v: &RuleValue) -> String {
    match &v.rule_content {
        None => v.tool_name.clone(),
        Some(content) => format!("{}({})", v.tool_name, escape(content)),
    }
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('(', "\\(").replace(')', "\\)")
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
    (0..bytes.len()).find(|&i| bytes[i] == target && preceding_backslashes(bytes, i).is_multiple_of(2))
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

/// 路径模式匹配 — 对照 `matchingRuleForInput`
///
/// pattern 支持 glob：`src/**`、`*.ts`、`/abs/path`、`~/.wem/**`。
/// 无效模式返回 false（fail-closed：匹配失败 → 走默认 Ask，不会误放行）。
pub fn path_matches(pattern: &str, path: &Path) -> bool {
    let matcher = match Glob::new(pattern) {
        Ok(g) => g.compile_matcher(),
        Err(_) => return false,
    };
    matcher.is_match(path)
}

// ─── 命令匹配（前缀语义 + token 边界）─────────────────────────

/// 命令模式匹配 — 对照 Claude Code `shellRuleMatching`
///
/// 两种形式：
/// - `prefix:*` → 命令以 prefix 开头且 prefix 后为 token 边界（空格/Tab/行尾）
///   例：`npm run:*` 匹配 `npm run dev`，**不**匹配 `npm runtime`
/// - 其余 → 精确相等（忽略首尾空白）
pub fn command_matches(pattern: &str, command: &str) -> bool {
    if let Some(prefix) = pattern.strip_suffix(":*") {
        if command.trim() == prefix {
            return true;
        }
        if let Some(rest) = command.strip_prefix(prefix) {
            // prefix 后须为空白分隔符（token 边界），防止 `npm run` 误匹配 `npm runtime`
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
        use std::path::PathBuf;
        assert!(path_matches("src/**/*.ts", &PathBuf::from("src/a/b.ts")));
        assert!(path_matches("*.env", &PathBuf::from(".env")));
        assert!(!path_matches("*.env", &PathBuf::from("config.json")));
    }
}
