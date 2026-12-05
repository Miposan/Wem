//! System 组装 — system prompt 的编排归上下文管理域
//!
//! 「静态基底 + 工具指南 + override」的拼装规则只写在这里。运行时环境
//! 作为独立 ContextEntry 保存。文案来自 PromptText（模板与编排分离：措辞
//! 归业务侧，组合归上下文）。

/// - override 非空：override 顶掉身份段与规则段（用户接管角色定义），
///   工具指南与安全段照旧追加——安全是行为底线，不是角色定义
/// - 默认结构：identity → tools → rules → safety → folder_doc
///
/// folder_doc 是文件夹事实、会话期稳定，放静态区尾部不破坏前缀缓存。
pub(crate) fn assemble(
    tools: &crate::agent::tools::AgentToolSet,
    working_dir: &std::path::Path,
    system_prompt_override: Option<&str>,
    folder_doc: &str,
    is_global: bool,
    prompt: &dyn crate::agent::prompt_text::PromptText,
) -> String {
    let tool_guides = tools.prompts();

    // 角色定义（身份 + 规则）三选一：客户端 override 接管 / 全局助手 / 文件夹 agent。
    // 纪律随角色走：override 换的是角色，行为底线（先读后写/最小改动/验证）
    // 仍由系统追加精简版——子 agent 与自定义身份都适用
    let (identity, rules) = match system_prompt_override.filter(|s| !s.trim().is_empty()) {
        Some(ov) => (ov.trim().to_string(), prompt.sub_agent_rules()),
        None if is_global => (
            prompt.assistant_identity(working_dir),
            prompt.assistant_rules(),
        ),
        None => (prompt.main_identity(working_dir), prompt.rules()),
    };
    let mut parts = vec![identity];
    if !tool_guides.is_empty() {
        parts.push(prompt.tools_section(&tool_guides));
    }
    parts.push(rules);
    // 安全段与角色定义分离：AgentConfig.system_prompt_override 是协议级字段，
    // 主 agent 被客户端覆写时也不该静默失去安全底线
    parts.push(prompt.safety());
    if !folder_doc.is_empty() {
        parts.push(folder_doc.to_string());
    }
    parts.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_tool_set() -> crate::agent::tools::AgentToolSet {
        let tools = crate::agent::tools::ToolRegistry::new();
        crate::agent::tools::AgentToolSet::resolve(
            &tools,
            &tools.all_names(),
            &[],
            &[],
            crate::agent::context::ContextPolicy::default().tool_schema_budget,
        )
    }

    /// override 换的是角色定义，不是行为底线：客户端覆写 system prompt（协议级
    /// 字段，子 agent 用的也是它）时安全段仍要追加
    #[test]
    fn override_keeps_the_safety_section() {
        let tool_set = empty_tool_set();
        let wd = std::path::Path::new("/tmp/wem-test");
        let prompt = crate::tests::TestPrompt::default();
        let out = assemble(
            &tool_set,
            wd,
            Some("  自定义角色定义  "),
            "",
            false,
            &prompt,
        );
        assert!(
            out.starts_with("自定义角色定义"),
            "override 顶掉身份段，且去掉首尾空白: {out:?}"
        );
        assert!(
            out.contains("<safety>"),
            "override 路径必须保留安全段（标记）: {out:?}"
        );
        assert!(
            !out.contains("<main-identity"),
            "默认身份段被 override 接管（标记）: {out:?}"
        );
    }
}
