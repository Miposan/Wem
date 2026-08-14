//! Permission — 工具执行前的权限拦截与决策
//!
//! 核心认知：bypass 不是万能钥匙。三道防线（deny 规则 / ask 规则 / 危险路径）
//! 对 Bypass 免疫。详见 [`engine`] 的 check 方法文档。
//!
//! 模块组织：
//! - [`engine`] — PermissionEngine（决策引擎）+ ToolCall + RuleSet
//! - [`model`] — 数据模型（Mode/Behavior/Rule/Decision/Reason/Update/Approval）
//! - [`safety`] — 危险路径保护（bypass-immune）
//! - [`rule`] — 规则解析与匹配
//! - [`config`] — `.wem/permissions.json` 加载

pub mod config;
pub mod engine;
pub mod model;
pub mod rule;
pub mod safety;

pub use config::{global_config_path, home_dir, project_config_path, LoadedRule, PermissionConfig};
pub use engine::{PermissionEngine, ToolCall};
pub use model::*;
pub use rule::{command_matches, parse_rule, path_matches, rule_to_string};
pub use safety::{check_path_safety, contains_path_traversal, path_in_working_dirs};
