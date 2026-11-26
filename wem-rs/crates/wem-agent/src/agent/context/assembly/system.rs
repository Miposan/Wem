//! System 组装 — system prompt 的编排归上下文管理域
//!
//! 「静态基底 + 工具指南 + override」的拼装规则只写在这里。运行时环境
//! 作为独立 ContextEntry 保存。静态文案模板在
//! prompt（模板与编排分离：文案归 prompt，组合归上下文）。

/// 组装 system prompt。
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
) -> String {
    let tool_guides = tools.prompts();

    // 角色定义（身份 + 规则）三选一：客户端 override 接管 / 全局助手 / 文件夹 agent。
    // 纪律随角色走：override 换的是角色，行为底线（先读后写/最小改动/验证）
    // 仍由系统追加精简版——子 agent 与自定义身份都适用
    let (identity, rules) = match system_prompt_override.filter(|s| !s.trim().is_empty()) {
        Some(ov) => (
            ov.trim().to_string(),
            super::prompt::sub_agent_rules_section(),
        ),
        None if is_global => (
            super::prompt::assistant_identity_section(working_dir),
            super::prompt::assistant_rules_section(),
        ),
        None => (
            super::prompt::identity_section(working_dir),
            super::prompt::rules_section(),
        ),
    };
    let mut parts = vec![identity];
    if !tool_guides.is_empty() {
        parts.push(super::prompt::tools_section(&tool_guides));
    }
    parts.push(rules);
    // 安全段与角色定义分离：AgentConfig.system_prompt_override 是协议级字段，
    // 主 agent 被客户端覆写时也不该静默失去安全底线
    parts.push(super::prompt::safety_section());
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
            crate::agent::tools::ToolRole::Main,
            &[],
            &[],
            wem_protocol::agent::context::ContextPolicy::default().tool_schema_budget,
        )
    }

    /// 前缀缓存的前提：system 组装不随时间变化（时间戳已移出，时间走 current_time 工具），
    /// 同一输入两次组装逐字节相等，且不含当天日期串
    #[test]
    fn system_is_byte_stable() {
        let tool_set = empty_tool_set();
        let wd = std::path::Path::new("/tmp/wem-test");
        let a = assemble(&tool_set, wd, None, "", false);
        let b = assemble(&tool_set, wd, None, "", false);
        assert_eq!(a, b);
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        assert!(!a.contains(&today), "system 不应包含日期（时间戳已移出）");
    }

    /// override 换的是角色定义，不是行为底线：客户端覆写 system prompt（协议级
    /// 字段，子 agent 用的也是它）时安全段仍要追加
    #[test]
    fn override_keeps_the_safety_section() {
        let tool_set = empty_tool_set();
        let wd = std::path::Path::new("/tmp/wem-test");
        let out = assemble(&tool_set, wd, Some("  自定义角色定义  "), "", false);
        assert!(
            out.starts_with("自定义角色定义"),
            "override 顶掉身份段，且去掉首尾空白: {out:?}"
        );
        assert!(
            out.contains(crate::agent::context::assembly::prompt::safety_section().as_str()),
            "override 路径必须保留安全段: {out:?}"
        );
        assert!(
            !out.contains("You are Wem Agent"),
            "默认身份段被 override 接管: {out:?}"
        );
    }
}
