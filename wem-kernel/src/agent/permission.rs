//! Permission Gate — 工具执行前的权限拦截
//!
//! 当前实现为简化版：所有操作 auto。
//! 后续 P2 阶段实现完整的 auto/ask/deny 规则。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Permission {
    Auto,
    Ask,
    Deny,
}

pub struct PermissionGate {
    /// 已批准的 (tool_name, args_hash) 集合
    approved: std::collections::HashSet<String>,
}

impl PermissionGate {
    pub fn new() -> Self {
        Self {
            approved: std::collections::HashSet::new(),
        }
    }

    /// 检查权限。当前策略：全部 Auto。
    /// 缓存逻辑保留，用于 Ask 审批通过后的记录。
    pub fn check_with_cache(&mut self, tool_name: &str, args: &serde_json::Value) -> Permission {
        let cache_key = format!("{}:{}", tool_name, simple_hash(args));
        if self.approved.contains(&cache_key) {
            return Permission::Auto;
        }
        // TODO: P2 阶段根据规则表决定 Auto/Ask/Deny
        Permission::Auto
    }

    /// 记录用户审批通过的工具调用，后续同参数自动放行
    pub fn approve(&mut self, tool_name: &str, args: &serde_json::Value) {
        let cache_key = format!("{}:{}", tool_name, simple_hash(args));
        self.approved.insert(cache_key);
    }
}

fn simple_hash(v: &serde_json::Value) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let s = v.to_string();
    let mut hasher = DefaultHasher::new();
    s.hash(&mut hasher);
    format!("{:x}", hasher.finish())
}
