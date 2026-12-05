//! 提示面：列模板与取渲染结果
//!
//! prompts 是 server 预置的提问模板：list_prompts 报有哪些模板、每个要什么
//! 参数；get_prompt 带着参数取回来，渲染是 server 的事。
//!
//! 两个工具只在 server 声明了 prompts 能力面时装（判据在 capabilities）。

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use rmcp::model::{
    GetPromptRequestParam, GetPromptResult, PaginatedRequestParam, Prompt, PromptMessage,
    PromptMessageContent, PromptMessageRole,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use crate::agent::tools::{Tool, ToolContext, ToolResult, parse_tool_args, schema_for};

use super::capabilities::prefixed_name;
use super::pagination;
use super::resources::{render_contents, spill_blob};
use super::transport::{McpServiceHandle, within};

// ─── list_prompts ─────────────────────────────────────────────────

pub(super) struct ListPrompts {
    name: String,
    service: Arc<McpServiceHandle>,
}

impl ListPrompts {
    pub(super) fn new(server: &str, service: &Arc<McpServiceHandle>) -> Self {
        Self {
            name: prefixed_name(server, "list_prompts"),
            service: service.clone(),
        }
    }
}

/// 无参数工具：空参数结构（schemars 生成 {"type":"object"}，模型无需传参）
#[derive(Deserialize, JsonSchema)]
struct ListPromptsArgs {}

#[async_trait]
impl Tool for ListPrompts {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        "List this MCP server's prompt templates (name, description, argument names)"
    }

    fn input_schema(&self) -> Value {
        schema_for::<ListPromptsArgs>()
    }

    fn prompt(&self) -> &str {
        "List the prompt templates this MCP server offers.\n\
         **When to use**: before get_prompt — it needs a template name and the \
         arguments printed here.\n\
         The whole list is returned; pagination is handled for you."
    }

    fn summary(&self, _args: &Value, _result: &ToolResult) -> String {
        "列出 MCP 提示模板".into()
    }

    async fn execute(&self, _args: Value, _ctx: &ToolContext) -> ToolResult {
        let prompts = pagination::collect("prompts/list", |cursor| {
            let service = self.service.clone();
            async move {
                let result = service
                    .request("prompts/list", |service| {
                        let params = PaginatedRequestParam {
                            cursor: cursor.clone(),
                        };
                        async move { service.list_prompts(Some(params)).await }
                    })
                    .await?;
                Ok((result.prompts, result.next_cursor))
            }
        });
        let prompts = match within(self.service.timeouts().discover, "prompts/list", prompts).await
        {
            Ok(prompts) => prompts,
            Err(reason) => return ToolResult::soft_error(reason),
        };

        let mut out = format!("Prompts ({}):\n", prompts.len());
        if prompts.is_empty() {
            out.push_str("  (none)\n");
        }
        for prompt in &prompts {
            out.push_str(&format!("- {}\n", prompt_line(prompt)));
        }
        ToolResult::ok(out.trim_end().to_string())
    }
}

/// 一条模板的人可读行：名字、说明、参数名（必填的标出来）
fn prompt_line(prompt: &Prompt) -> String {
    let mut line = prompt.name.clone();
    if let Some(description) = &prompt.description {
        line.push_str(&format!(" — {description}"));
    }
    if let Some(arguments) = &prompt.arguments
        && !arguments.is_empty()
    {
        let names: Vec<String> = arguments
            .iter()
            .map(|argument| {
                if argument.required.unwrap_or(false) {
                    format!("{} (required)", argument.name)
                } else {
                    argument.name.clone()
                }
            })
            .collect();
        line.push_str(&format!(" — arguments: {}", names.join(", ")));
    }
    line
}

// ─── get_prompt ───────────────────────────────────────────────────

pub(super) struct GetPrompt {
    name: String,
    service: Arc<McpServiceHandle>,
}

impl GetPrompt {
    pub(super) fn new(server: &str, service: &Arc<McpServiceHandle>) -> Self {
        Self {
            name: prefixed_name(server, "get_prompt"),
            service: service.clone(),
        }
    }
}

#[derive(Deserialize, JsonSchema)]
struct GetPromptArgs {
    /// Prompt template name, as list_prompts printed it.
    name: String,
    /// Template arguments: argument name to value. Required ones must be here,
    /// otherwise the server rejects the call.
    #[serde(default)]
    arguments: Option<HashMap<String, String>>,
}

#[async_trait]
impl Tool for GetPrompt {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        "Render one prompt template from this MCP server with the given arguments"
    }

    fn input_schema(&self) -> Value {
        schema_for::<GetPromptArgs>()
    }

    fn prompt(&self) -> &str {
        "Get a prompt template rendered by the MCP server, e.g. a review template \
         that takes the code as an argument.\n\
         **When to use**: after list_prompts showed the template you want.\n\
         The rendered messages come back as text with their roles; images and \
         embedded resources are reported by path, not pasted in."
    }

    fn summary(&self, args: &Value, _result: &ToolResult) -> String {
        format!(
            "取 MCP 提示 {}",
            args.get("name").and_then(Value::as_str).unwrap_or("")
        )
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolResult {
        let args: GetPromptArgs = match parse_tool_args(args) {
            Ok(args) => args,
            Err(error) => return ToolResult::error(error),
        };
        let mut request = GetPromptRequestParam {
            name: args.name,
            arguments: None,
        };
        if let Some(arguments) = args.arguments {
            let mut map = serde_json::Map::with_capacity(arguments.len());
            for (key, value) in arguments {
                map.insert(key, Value::String(value));
            }
            request.arguments = Some(map);
        }
        let result = within(
            self.service.timeouts().call,
            "prompts/get",
            self.service.request("prompts/get", |service| {
                let request = request.clone();
                async move { service.get_prompt(request).await }
            }),
        )
        .await;
        let result = match result {
            Ok(result) => result,
            Err(reason) => return ToolResult::soft_error(reason),
        };
        match render_prompt(result, ctx.artifacts.as_ref()).await {
            Ok(text) => ToolResult::ok(text),
            Err(reason) => ToolResult::soft_error(reason),
        }
    }
}

/// 渲染结果的呈现：说明在前，然后每条消息一段，标头写角色。
/// 二进制不出上下文（图落盘、内嵌资源走资源那套）
async fn render_prompt(
    result: GetPromptResult,
    artifacts: &dyn crate::agent::tools::ArtifactStore,
) -> Result<String, String> {
    let mut out = String::new();
    if let Some(description) = &result.description {
        out.push_str(description);
        out.push_str("\n\n");
    }
    if result.messages.is_empty() {
        return Err("prompts/get 回的消息是空的".to_string());
    }
    for message in result.messages {
        let role = match message.role {
            PromptMessageRole::User => "user",
            PromptMessageRole::Assistant => "assistant",
        };
        let body = render_message(message, artifacts).await?;
        out.push_str(&format!("[{role}]\n{body}\n\n"));
    }
    Ok(out.trim_end().to_string())
}

async fn render_message(
    message: PromptMessage,
    artifacts: &dyn crate::agent::tools::ArtifactStore,
) -> Result<String, String> {
    Ok(match message.content {
        PromptMessageContent::Text { text } => text,
        PromptMessageContent::Image { image } => {
            let (path, bytes) = spill_blob(artifacts, &image.data, Some(&image.mime_type)).await?;
            format!(
                "(image saved to {} — {bytes} bytes, {})",
                path.display(),
                image.mime_type
            )
        }
        PromptMessageContent::Resource { resource } => {
            render_contents(vec![resource.raw.resource], artifacts).await?
        }
        PromptMessageContent::ResourceLink { link } => {
            format!("(resource link: {} — {})", link.uri, link.name)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::{
        AnnotateAble, EmbeddedResource, PromptArgument, RawEmbeddedResource, ResourceContents,
    };

    fn prompt_messages(messages: Vec<PromptMessage>) -> GetPromptResult {
        GetPromptResult {
            description: Some("审阅一段代码".to_string()),
            messages,
        }
    }

    fn text_message(text: &str) -> PromptMessage {
        PromptMessage::new_text(PromptMessageRole::User, text)
    }

    /// 文本参数原样渲染进结果，角色标头分开各条消息
    #[tokio::test]
    async fn text_messages_keep_their_roles() {
        let rendered = render_prompt(
            prompt_messages(vec![
                text_message("请审阅：fn main() {}"),
                PromptMessage::new_text(PromptMessageRole::Assistant, "看过了"),
            ]),
            &crate::agent::sessions::artifact_store::SessionArtifactStore::new("unused"),
        )
        .await
        .unwrap();

        assert_eq!(
            rendered,
            "审阅一段代码\n\n[user]\n请审阅：fn main() {}\n\n[assistant]\n看过了"
        );
    }

    /// 图片消息不进上下文：落盘给路径
    #[tokio::test]
    async fn image_messages_are_saved_instead_of_pasted() {
        // 图片落盘进数据根（session_dir），先把它指到临时目录
        crate::tests::init_test_data_root();
        let session = format!("mcp-prompt-test-{}", uuid::Uuid::new_v4().simple());
        let store = crate::agent::sessions::artifact_store::SessionArtifactStore::new(&session);
        let rendered = render_prompt(
            prompt_messages(vec![PromptMessage::new_image(
                PromptMessageRole::User,
                b"png-bytes",
                "image/png",
                None,
                None,
            )]),
            &store,
        )
        .await
        .unwrap();

        assert!(
            !rendered.contains("cG5nLWJ5dGVz"),
            "base64 不该进上下文: {rendered}"
        );
        assert!(rendered.contains(".png"), "{rendered}");
        let path = rendered
            .split("saved to ")
            .nth(1)
            .and_then(|rest| rest.split(" — ").next())
            .expect("路径要写在结果里");
        assert_eq!(tokio::fs::read(path).await.unwrap(), b"png-bytes");
        let _ = tokio::fs::remove_dir_all(wem_layout::session_dir(&session)).await;
    }

    /// 内嵌资源走资源那套：文本直出
    #[tokio::test]
    async fn embedded_resources_are_rendered_as_resource_contents() {
        let embedded = PromptMessage::new_resource(
            PromptMessageRole::User,
            "wem://doc/1".to_string(),
            Some("text/plain".to_string()),
            Some("文档正文".to_string()),
            None,
            None,
            None,
        );
        assert!(matches!(
            embedded.content,
            PromptMessageContent::Resource {
                resource: EmbeddedResource { .. }
            }
        ));
        assert_eq!(
            render_prompt(
                prompt_messages(vec![embedded]),
                &crate::agent::sessions::artifact_store::SessionArtifactStore::new("unused"),
            )
            .await,
            Ok("审阅一段代码\n\n[user]\n文档正文".to_string())
        );

        // 二进制内嵌资源：同样落盘，不把 base64 塞进上下文
        let blob = ResourceContents::BlobResourceContents {
            uri: "wem://blob".to_string(),
            mime_type: Some("application/octet-stream".to_string()),
            blob: "cGF5bG9hZA==".to_string(),
            meta: None,
        };
        let message = PromptMessage {
            role: PromptMessageRole::User,
            content: PromptMessageContent::Resource {
                resource: RawEmbeddedResource {
                    meta: None,
                    resource: blob,
                }
                .no_annotation(),
            },
        };
        let session = format!("mcp-prompt-test-{}", uuid::Uuid::new_v4().simple());
        let store = crate::agent::sessions::artifact_store::SessionArtifactStore::new(&session);
        let rendered = render_prompt(prompt_messages(vec![message]), &store)
            .await
            .unwrap();
        assert!(rendered.contains("binary content saved to"), "{rendered}");
        assert!(!rendered.contains("cGF5bG9hZA=="), "{rendered}");
        let _ = tokio::fs::remove_dir_all(wem_layout::session_dir(&session)).await;
    }

    /// 参数名清单：必填的标出来，没有参数的模板不画蛇添足
    #[test]
    fn prompt_lines_show_arguments() {
        let with_arguments = Prompt::new(
            "review",
            Some("审阅一段代码"),
            Some(vec![
                PromptArgument {
                    name: "code".to_string(),
                    title: None,
                    description: None,
                    required: Some(true),
                },
                PromptArgument {
                    name: "style".to_string(),
                    title: None,
                    description: None,
                    required: Some(false),
                },
            ]),
        );
        assert_eq!(
            prompt_line(&with_arguments),
            "review — 审阅一段代码 — arguments: code (required), style"
        );
        assert_eq!(
            prompt_line(&Prompt::new("daily", None::<String>, None)),
            "daily"
        );
    }
}
