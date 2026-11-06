//! 工具调用的风险结论。
//!
//! 该类型属于检查域，不属于工具声明。工具只负责交出路径、命令和来源
//! 提示；如何合并与裁决由 PermissionEngine 完成。

#[derive(Debug, Clone)]
pub enum ToolVerdict {
    /// 硬阻断，任何规则都不能豁免。
    Forbid { reason: String },
    /// 需要用户确认；Session allow 可按 allow_key 豁免。
    Confirm { reason: String, allow_key: String },
}
