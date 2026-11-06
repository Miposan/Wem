//! System 组装 — system prompt 的编排归上下文管理域
//!
//! 「静态基底 + 工具指南 + 环境段 + override」的拼装规则只写在这里（此前
//! 散在 pipeline 里「拿 prompt.rs 结果再手动拼环境段」）。静态文案模板在
//! prompt（模板与编排分离：文案归 prompt，组合归上下文）。

/// 组装 system prompt。
/// - override 非空：只保留 override + 工具指南（用户接管角色定义）
/// - 默认结构：identity → tools → rules → safety → project_doc → 环境段
///
/// project_doc 是项目事实、会话期稳定，放静态区尾部不破坏前缀缓存；
/// 环境段最易变，永远排最后
pub(crate) fn assemble(
    tools: &crate::agent::tools::AgentToolSet,
    working_dir: &std::path::Path,
    system_prompt_override: Option<&str>,
    project_doc: &str,
    environment_section: &str,
    is_global: bool,
) -> String {
    let tool_guides = tools.prompts();

    if let Some(ov) = system_prompt_override.filter(|s| !s.trim().is_empty()) {
        let mut parts = vec![ov.trim().to_string()];
        if !tool_guides.is_empty() {
            parts.push(super::prompt::tools_section(&tool_guides));
        }
        // 纪律随角色走：override 换的是角色定义（子 agent / 自定义身份），
        // 行为底线（先读后写/最小改动/验证）由系统追加——精简版
        parts.push(super::prompt::sub_agent_rules_section());
        if !project_doc.is_empty() {
            parts.push(project_doc.to_string());
        }
        if !environment_section.is_empty() {
            parts.push(environment_section.to_string());
        }
        return parts.join("\n\n");
    }

    // 身份与规则按业务定位分流：全局助手（管家/对话优先）vs 项目 agent（执行者）
    let (identity, rules) = if is_global {
        (
            super::prompt::assistant_identity_section(working_dir),
            super::prompt::assistant_rules_section(),
        )
    } else {
        (
            super::prompt::identity_section(working_dir),
            super::prompt::rules_section(),
        )
    };
    let mut parts = vec![identity];
    if !tool_guides.is_empty() {
        parts.push(super::prompt::tools_section(&tool_guides));
    }
    parts.push(rules);
    parts.push(super::prompt::safety_section());
    if !project_doc.is_empty() {
        parts.push(project_doc.to_string());
    }
    if !environment_section.is_empty() {
        parts.push(environment_section.to_string());
    }
    parts.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 前缀缓存的前提：system 组装不随时间变化（时间戳已移出，时间走 current_time 工具），
    /// 同一输入两次组装逐字节相等，且不含当天日期串
    #[test]
    fn system_is_byte_stable() {
        let tools = crate::agent::tools::ToolRegistry::new();
        let tool_set = crate::agent::tools::AgentToolSet::resolve(
            &tools,
            crate::agent::tools::ToolRole::Main,
            &[],
        );
        let wd = std::path::Path::new("/tmp/wem-test");
        let a = assemble(&tool_set, wd, None, "", "", false);
        let b = assemble(&tool_set, wd, None, "", "", false);
        assert_eq!(a, b);
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        assert!(!a.contains(&today), "system 不应包含日期（时间戳已移出）");
    }
}
