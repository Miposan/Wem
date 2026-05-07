//! Permission Gate — 工具执行前的权限拦截
//!
//! 三种权限决策：
//! - **Auto**：自动放行，无需用户干预
//! - **Ask**：需要用户通过前端 UI 审批后才能执行
//! - **Deny**：直接拒绝
//!
//! 当前实现为简化版：所有操作默认 Auto。
//! 已审批的 (tool_name, args_hash) 会被缓存，后续同参数的调用自动放行。
//! 后续 P2 阶段实现完整的规则表，根据工具类型和参数内容决定 Auto/Ask/Deny。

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
