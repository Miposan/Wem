//! re-export 权限协议类型（定义在 wem-protocol）
//!
//! 权限数据模型（模式/行为/规则/决策/审批）是客户端↔服务端共享的契约，
//! 统一放 wem-protocol。内核通过 `crate::agent::permission::{...}` 使用。

pub use wem_protocol::permission::{
    ApprovalDecision, Behavior, Decision, DecisionReason, PermissionMode, PermissionRule,
    RuleSource, RuleUpdate, RuleValue,
};
