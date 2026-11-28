//! 权限配置加载
//!
//! 加载 .wem/permissions.json（Folder）与 ~/.wem/permissions.json（Global）。
//!
//! 与 settings.rs 的区别：settings 是前端管 schema、后端仅做文件 I/O 的用户设置；
//! 权限配置是后端安全核心，schema 由后端定义与校验——绝不允许前端随意写入绕过。

use std::fmt;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use wem_protocol::wire::agent::permission::{Behavior, RuleSource, RuleValue};

use super::rule::parse_rule;

/// 配置文件原始结构（字符串列表，未解析成 RuleValue）
///
/// ```json
/// {
///   "bypass": false,
///   "deny":  ["shell_exec(rm -rf:*)", "read_file(.env)"],
///   "ask":   ["shell_exec(npm publish:*)"]
/// }
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PermissionConfig {
    /// 免打扰开关：true 时跳过一切 Ask（ask 规则 / 危险路径 / 危险命令），
    /// 工具直接放行。deny 规则与工具级 Forbid 仍生效——bypass 解决「被打扰」，
    /// 不是「无约束」。Global 与 Folder 任一处为 true 即生效
    #[serde(default)]
    pub bypass: bool,
    #[serde(default)]
    pub deny: Vec<String>,
    #[serde(default)]
    pub ask: Vec<String>,
}

/// 一条已解析的本地规则（绑定来源）
pub struct LoadedRule {
    pub value: RuleValue,
    pub behavior: Behavior,
    pub source: RuleSource,
}

/// 权限配置无法读取或解析。引擎保留错误并 fail-closed，不能把损坏文件
/// 当成“没有规则”；否则 deny/ask 会静默消失。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionConfigError {
    pub path: PathBuf,
    pub message: String,
}

impl fmt::Display for PermissionConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.message)
    }
}

impl std::error::Error for PermissionConfigError {}

impl PermissionConfig {
    /// 从文件加载。文件不存在表示该层没有配置；读取或解析失败必须把
    /// 错误交给引擎，由引擎统一拒绝，不能静默替换成空规则。
    pub fn load(path: &Path) -> Result<Self, PermissionConfigError> {
        match std::fs::read_to_string(path) {
            Ok(content) => parse(path, &content),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(PermissionConfigError {
                path: path.to_path_buf(),
                message: format!("读取失败: {error}"),
            }),
        }
    }

    /// 将字符串规则列表解析成 (RuleValue, Behavior) 对。只读 deny / ask：
    /// 引擎是「缺省放行」模型，没有「常驻 allow」的位置（会话级 allow 由
    /// 审批浮层的「以后都允许」产生，只活在内存里）
    pub fn to_rules(&self, source: RuleSource) -> Vec<LoadedRule> {
        let mut out = Vec::new();
        for s in &self.deny {
            out.push(LoadedRule {
                value: parse_rule(s),
                behavior: Behavior::Deny,
                source,
            });
        }
        for s in &self.ask {
            out.push(LoadedRule {
                value: parse_rule(s),
                behavior: Behavior::Ask,
                source,
            });
        }
        out
    }
}

fn parse(path: &Path, content: &str) -> Result<PermissionConfig, PermissionConfigError> {
    serde_json::from_str(content).map_err(|error| PermissionConfigError {
        path: path.to_path_buf(),
        message: format!("解析失败: {error}"),
    })
}

// ─── 配置路径 ──────────────────────────────────────────────────

/// 全局配置路径 ~/.wem/permissions.json
pub fn global_config_path() -> Option<PathBuf> {
    home_dir().map(|h| h.join(".wem").join("permissions.json"))
}

/// 文件夹配置路径 <working_dir>/.wem/permissions.json
pub fn folder_config_path(working_dir: &Path) -> PathBuf {
    working_dir.join(".wem").join("permissions.json")
}

/// 家目录：Unix 取 $HOME，Windows 取 $USERPROFILE
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_config_is_an_error_not_empty_rules() {
        let error = parse(Path::new(".wem/permissions.json"), "{").unwrap_err();
        assert!(error.message.contains("解析失败"));
    }

    #[test]
    fn bypass_flag_parses_and_defaults_off() {
        let on = parse(
            Path::new(".wem/permissions.json"),
            r#"{"bypass": true, "deny": [], "ask": []}"#,
        )
        .unwrap();
        assert!(on.bypass);
        // 旧配置文件没有 bypass 字段 → 关（默认不打扰的行为不变）
        let legacy = parse(Path::new(".wem/permissions.json"), r#"{"deny": []}"#).unwrap();
        assert!(!legacy.bypass);
    }
}
