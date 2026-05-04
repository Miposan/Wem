//! Prompt Assembly — System Prompt 模块化拼接
//!
//! 将身份、工具指南、行为规则、安全约束分节组装，
//! 每个章节独立可测，便于后续扩展（项目上下文、CLAUDE.md 等）。

use crate::agent::tools::ToolRegistry;

pub struct PromptAssembly;

impl PromptAssembly {
    pub fn new() -> Self {
        Self
    }

    pub fn build(
        &self,
        allowed_tools: &[String],
        registry: &ToolRegistry,
        working_dir: &std::path::Path,
        system_prompt_override: Option<&str>,
    ) -> String {
        let mut parts = Vec::new();

        // 用户自定义 system prompt 优先：直接替换整个 system prompt
        if let Some(override_prompt) = system_prompt_override {
            if !override_prompt.trim().is_empty() {
                parts.push(override_prompt.trim().to_string());
                let tool_guides = registry.tool_prompts(allowed_tools);
                if !tool_guides.is_empty() {
                    parts.push(Self::tools_section(&tool_guides));
                }
                return parts.join("\n\n");
            }
        }

        parts.push(Self::identity_section(working_dir));

        let tool_guides = registry.tool_prompts(allowed_tools);
        if !tool_guides.is_empty() {
            parts.push(Self::tools_section(&tool_guides));
        }

        parts.push(Self::rules_section());
        parts.push(Self::safety_section());

        parts.join("\n\n")
    }

    fn identity_section(working_dir: &std::path::Path) -> String {
        format!(
            "You are Wem Agent, an AI assistant embedded in the Wem knowledge management system.\n\
             You help users manage documents, blocks, and files in their knowledge base.\n\n\
             ## Environment\n\
             - Working directory: {}\n\
             - Current time: {}",
            working_dir.display(),
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
        )
    }

    fn tools_section(guides: &[(&str, &str)]) -> String {
        let mut section = "## Available Tools\n".to_string();
        for (name, guide) in guides {
            section.push_str(&format!("\n### {}\n{}\n", name, guide));
        }
        section
    }

    fn rules_section() -> String {
        "## Behavior Rules\n\
         1. **Use tools proactively** — when a task involves file access or command execution, use tools rather than guessing.\n\
         2. **Read before write** — always read a file before editing to understand current content.\n\
         3. **Minimal edits** — prefer `file_edit` over `file_write` for modifications; change only what needs changing.\n\
         4. **Concise responses** — be brief and direct. Do not explain what you did unless asked.\n\
         5. **Error recovery** — if a tool fails, explain the error and suggest alternatives. Do not retry without changing your approach.\n\
         6. **Step by step** — for complex tasks, break them into clear sequential steps and execute one at a time.".to_string()
    }

    fn safety_section() -> String {
        "## Safety\n\
         - Preserve existing file content unless explicitly asked to overwrite.\n\
         - Do not execute destructive shell commands (rm -rf, git push --force, etc.) without explaining the consequences.\n\
         - Report errors clearly with full context.".to_string()
    }
}
