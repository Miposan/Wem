//! 权限配置加载
//!
//! 加载 .wem/permissions.json（Project）与 ~/.wem/permissions.json（Global）。
//!
//! 与 settings.rs 的区别：settings 是前端管 schema、后端仅做文件 I/O 的用户设置；
//! 权限配置是后端安全核心，schema 由后端定义与校验——绝不允许前端随意写入绕过。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use wem_protocol::permission::{Behavior, RuleSource, RuleValue};

use super::rule::parse_rule;

/// 配置文件原始结构（字符串列表，未解析成 RuleValue）
///
/// ```json
/// {
///   "mode": "bypass",
///   "deny":  ["shell_exec(rm -rf:*)", "file_read(.env)"],
///   "ask":   ["Bash(npm publish:*)"]
/// }
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PermissionConfig {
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

impl PermissionConfig {
    /// 从文件加载（不存在或解析失败 → 默认空，fail-open 配置层，引擎层仍 fail-closed）
    pub fn load(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(content) => serde_json::from_str(&content).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    /// 将字符串规则列表解析成 (RuleValue, Behavior) 对（仅 deny/ask，bypass 模型下无 allow）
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

// ─── 配置路径 ──────────────────────────────────────────────────

/// 全局配置路径 ~/.wem/permissions.json
pub fn global_config_path() -> Option<PathBuf> {
    home_dir().map(|h| h.join(".wem").join("permissions.json"))
}

/// 项目配置路径 <working_dir>/.wem/permissions.json
pub fn project_config_path(working_dir: &Path) -> PathBuf {
    working_dir.join(".wem").join("permissions.json")
}

/// 家目录：Unix 取 $HOME，Windows 取 $USERPROFILE
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}
