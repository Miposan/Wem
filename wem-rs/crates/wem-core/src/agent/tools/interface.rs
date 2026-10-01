//! 接口 — 工具的声明面（Tool 本体 + 两个能力面 + 自检结论）
//!
//! 设计见 docs/agent-tools/02-工具系统架构.md 阶段一：
//! - Tool 本体：所有工具的基座，可选方法全部保守默认
//! - FsTool：文件系工具的能力面，交出要碰的路径（无默认实现，编译器强制）
//! - ShellTool：shell 工具的能力面，交出命令 + 自带判定（无默认实现，编译器强制）
//! - 「必须提供」由注册入口的泛型约束收窄（registry 的 register_fs / register_shell）

use std::path::PathBuf;

use async_trait::async_trait;

use super::context::ToolContext;
use super::result::ToolResult;

/// 所有 Agent 工具的基座。身份方法（name/description/input_schema）给模型看，
/// summary 给人看（无默认实现，每个工具必须写），其余可选方法全部保守默认。
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn input_schema(&self) -> serde_json::Value;
    fn prompt(&self) -> &str { "" }

    /// 给人看的界面摘要：这一次干了什么（如「读取 src/foo.rs（120 行）」）。
    /// 随结果事件发给客户端，客户端只管画、不按工具名分支。
    /// 可长可短：一句话为主，apply_patch 可带多行统计。
    fn summary(&self, args: &serde_json::Value, result: &ToolResult) -> String;

    /// 并发判据：默认不并行，只读工具自己写 true
    fn is_concurrency_safe(&self, _args: &serde_json::Value) -> bool { false }
    /// 结果大小上限（字符），默认四万
    fn max_result_chars(&self) -> usize { 40_000 }
    /// 语义校验（可选增强）：schema 管不了的检查，权限判定之前跑
    fn validate_input(&self, _args: &serde_json::Value) -> Result<(), String> { Ok(()) }

    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult;
}

// ─── 能力面 ────────────────────────────────────────────────

/// 文件系工具的能力面：交出本次调用要碰的路径。
///
/// 路径解析收在这个方法里：工具用同一个 extract + resolve 辅助函数供
/// path_targets 和 execute 共用，判定看到的和执行写到的就是同一条路径。
/// 归一化不做成独立的 normalize(&mut args) 步骤——每个工具的路径字段位置
/// 不同（file_read 在 path 字段、apply_patch 嵌在补丁正文里），通用默认
/// 实现写不出来。
pub trait FsTool: Tool {
    /// 本次调用要碰的全部路径，已按会话工作目录解析为绝对路径
    fn path_targets(&self, args: &serde_json::Value, working_dir: &std::path::Path) -> Vec<PathBuf>;
}

/// shell 工具的能力面：交出命令（供规则匹配与危险识别——判定阶段拿到
/// 命令后查危险识别器，verdict 因此不需要是工具的方法）
pub trait ShellTool: Tool {
    fn command_target(&self, args: &serde_json::Value) -> Option<String>;
}

/// 工具自检的两档结论（ShellTool::verdict 的返回值）
#[derive(Debug, Clone)]
pub enum ToolVerdict {
    /// 硬阻断，任何规则豁免不了（引擎链首直接拒绝）
    Forbid { reason: String },
    /// 请求确认，可被 allow 规则按 allow_key 豁免（引擎链尾发 Ask）
    Confirm { reason: String, allow_key: String },
}

// ─── 配套 helper ───────────────────────────────────────────

/// 从 #[derive(JsonSchema)] 的 Args struct 自动生成 input_schema
pub fn schema_for<T: schemars::JsonSchema>() -> serde_json::Value {
    let generator = schemars::r#gen::SchemaGenerator::default();
    let root = generator.into_root_schema_for::<T>();
    serde_json::to_value(&root.schema).unwrap_or_else(|_| serde_json::json!({"type": "object"}))
}

/// 参数反序列化 + 错误翻译成人话（02 阶段二）。
///
/// serde 原文（"invalid type: integer `1`, expected a string at line 1 column 3"）
/// 模型看不全懂；serde_path_to_error 补上字段路径，错误说成
/// 「字段 command 的值：invalid type ...」——模型看到反馈就能改对。
pub fn parse_tool_args<'de, T: serde::Deserialize<'de>>(args: serde_json::Value) -> Result<T, String> {
    serde_path_to_error::deserialize(args)
        .map_err(|e| format!("字段 {} 的值无效：{}", e.path(), e.inner()))
}
