//! System 组装 — system prompt 的编排归上下文管理域
//!
//! 「静态基底 + 工具指南 + 环境段 + override」的拼装规则只写在这里（此前
//! 散在 pipeline 里「拿 prompt.rs 结果再手动拼环境段」）。静态文案模板在
//! crate::agent::prompt（模板与编排分离：文案归 prompt，组合归上下文）。

/// 组装 system prompt。
/// - override 非空：只保留 override + 工具指南（用户接管角色定义）
/// - 默认结构：identity → tools → rules → safety → 环境段（首组装时快照）
pub(crate) fn assemble(
    allowed_tools: &[String],
    tools: &crate::agent::tools::ToolRegistry,
    working_dir: &std::path::Path,
    system_prompt_override: Option<&str>,
    environment_section: &str,
    is_global: bool,
) -> String {
    let tool_guides = tools.tool_prompts(allowed_tools);

    if let Some(ov) = system_prompt_override.filter(|s| !s.trim().is_empty()) {
        let mut parts = vec![ov.trim().to_string()];
        if !tool_guides.is_empty() {
            parts.push(crate::agent::prompt::tools_section(&tool_guides));
        }
        if !environment_section.is_empty() {
            parts.push(environment_section.to_string());
        }
        return parts.join("\n\n");
    }

    // 身份与规则按业务定位分流：全局助手（管家/对话优先）vs 项目 agent（执行者）
    let (identity, rules) = if is_global {
        (
            crate::agent::prompt::assistant_identity_section(working_dir),
            crate::agent::prompt::assistant_rules_section(),
        )
    } else {
        (
            crate::agent::prompt::identity_section(working_dir),
            crate::agent::prompt::rules_section(),
        )
    };
    let mut parts = vec![identity];
    if !tool_guides.is_empty() {
        parts.push(crate::agent::prompt::tools_section(&tool_guides));
    }
    parts.push(rules);
    parts.push(crate::agent::prompt::safety_section());
    if !environment_section.is_empty() {
        parts.push(environment_section.to_string());
    }
    parts.join("\n\n")
}

/// 降级路径的 system（loop_runner 模型未注册时带空上下文走，随后报错）：
/// 无环境段（环境采集依赖 provider 路由，此路径拿不到）
pub fn system_fallback(
    allowed_tools: &[String],
    tools: &crate::agent::tools::ToolRegistry,
    working_dir: &std::path::Path,
    system_prompt_override: Option<&str>,
    is_global: bool,
) -> String {
    assemble(allowed_tools, tools, working_dir, system_prompt_override, "", is_global)
}
