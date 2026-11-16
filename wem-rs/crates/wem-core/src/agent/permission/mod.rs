//! Permission — 工具执行前的权限拦截与决策
//!
//! 核心认知：bypass 开关只免打扰（跳过 ask 规则 / 危险路径 / 危险命令），
//! 不解除约束——deny 规则与工具级 Forbid 仍然生效。详见 engine 的 check 方法文档。
//!
//! 模块组织：
//! - engine — PermissionEngine（决策引擎）+ ToolFacts + RuleSet
//! - verdict — Forbid / Confirm 风险结论
//! - danger — 危险命令识别器
//! - safety — 危险路径保护（未开免打扰时的日常拦截；开关是显式的「我知道风险」）
//! - rule — 规则解析与匹配
//! - config — .wem/permissions.json 加载
//!
//! 协议类型（Behavior/RuleValue/Decision/...）定义在
//! wem-protocol::permission，使用方直接从那里 import。

pub mod config;
pub mod danger;
pub mod engine;
pub mod rule;
pub mod safety;
pub mod verdict;

pub use config::{
    LoadedRule, PermissionConfig, PermissionConfigError, global_config_path, home_dir,
    project_config_path,
};
pub use engine::{PermissionEngine, RuleSet, ToolFacts};
pub use rule::{command_matches, parse_rule, path_matches, rule_to_string};
pub use safety::{check_path_safety, contains_path_traversal};
pub use verdict::ToolVerdict;
