//! 资源面：列清单（含模板）与读一份
//!
//! 两个工具只在 server 声明了 resources 能力面时装（判据在 capabilities）。
//! 资源不碰本地文件，所以走普通 Tool，不经 FsTool。

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use rmcp::model::{
    PaginatedRequestParam, ReadResourceRequestParam, Resource, ResourceContents, ResourceTemplate,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use crate::agent::tools::ArtifactStore;
use crate::agent::tools::{Tool, ToolContext, ToolResult, parse_tool_args, schema_for};

use super::capabilities::prefixed_name;
use super::pagination;
use super::transport::{McpServiceHandle, within};

// ─── list_resources ────────────────────────────────────────────────

pub(super) struct ListResources {
    name: String,
    service: Arc<McpServiceHandle>,
}

impl ListResources {
    pub(super) fn new(server: &str, service: &Arc<McpServiceHandle>) -> Self {
        Self {
            name: prefixed_name(server, "list_resources"),
            service: service.clone(),
        }
    }

    async fn resources(&self) -> Result<Vec<Resource>, String> {
        pagination::collect("resources/list", |cursor| {
            let service = self.service.clone();
            async move {
                let result = service
                    .request("resources/list", |service| {
                        let params = PaginatedRequestParam {
                            cursor: cursor.clone(),
                        };
                        async move { service.list_resources(Some(params)).await }
                    })
                    .await?;
                Ok((result.resources, result.next_cursor))
            }
        })
        .await
    }

    async fn templates(&self) -> Result<Vec<ResourceTemplate>, String> {
        pagination::collect("resources/templates/list", |cursor| {
            let service = self.service.clone();
            async move {
                let result = service
                    .request("resources/templates/list", |service| {
                        let params = PaginatedRequestParam {
                            cursor: cursor.clone(),
                        };
                        async move { service.list_resource_templates(Some(params)).await }
                    })
                    .await?;
                Ok((result.resource_templates, result.next_cursor))
            }
        })
        .await
    }
}

/// 无参数工具：空参数结构（schemars 生成 {"type":"object"}，模型无需传参）
#[derive(Deserialize, JsonSchema)]
struct ListResourcesArgs {}

#[async_trait]
impl Tool for ListResources {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        "List this MCP server's resources and resource templates (uri, name, mime type, description)"
    }

    fn input_schema(&self) -> Value {
        schema_for::<ListResourcesArgs>()
    }

    fn prompt(&self) -> &str {
        "List the resources this MCP server exposes.\n\
         **When to use**: before reading one — read_resource takes the uri printed here. \
         Templates use MCP uri-template syntax ({id}); substitute before reading.\n\
         The whole list is returned; pagination is handled for you."
    }

    fn summary(&self, _args: &Value, _result: &ToolResult) -> String {
        "列出 MCP 资源".into()
    }

    async fn execute(&self, _args: Value, _ctx: &ToolContext) -> ToolResult {
        let bound = self.service.timeouts().discover;
        let resources = match within(bound, "resources/list", self.resources()).await {
            Ok(resources) => resources,
            Err(reason) => return ToolResult::soft_error(reason),
        };
        // 模板是补充：取不到就记一笔，不把已经拿到的资源清单一起废掉。
        // resources 能力面允许 server 不实现 templates/list
        let templates = within(bound, "resources/templates/list", self.templates()).await;

        let mut out = format!("Resources ({}):\n", resources.len());
        if resources.is_empty() {
            out.push_str("  (none)\n");
        }
        for resource in &resources {
            out.push_str(&format!("- {}\n", resource_line(resource)));
        }
        match templates {
            Ok(templates) => {
                out.push_str(&format!("Resource templates ({}):\n", templates.len()));
                if templates.is_empty() {
                    out.push_str("  (none)\n");
                }
                for template in &templates {
                    out.push_str(&format!("- {}\n", template_line(template)));
                }
            }
            Err(reason) => out.push_str(&format!("Resource templates unavailable: {reason}\n")),
        }
        ToolResult::ok(out.trim_end().to_string())
    }
}

/// 一条资源的人可读行：uri、名字、mime、说明（有才写）
fn resource_line(resource: &Resource) -> String {
    let mut parts = vec![resource.uri.clone(), resource.name.clone()];
    if let Some(mime_type) = &resource.mime_type {
        parts.push(mime_type.clone());
    }
    if let Some(description) = &resource.description {
        parts.push(description.clone());
    }
    parts.join("  ")
}

/// 一条模板的人可读行：带占位符的 uri、名字、说明（有才写）
fn template_line(template: &ResourceTemplate) -> String {
    let mut parts = vec![template.uri_template.clone(), template.name.clone()];
    if let Some(mime_type) = &template.mime_type {
        parts.push(mime_type.clone());
    }
    if let Some(description) = &template.description {
        parts.push(description.clone());
    }
    parts.join("  ")
}

// ─── read_resource ────────────────────────────────────────────────

pub(super) struct ReadResource {
    name: String,
    service: Arc<McpServiceHandle>,
}

impl ReadResource {
    pub(super) fn new(server: &str, service: &Arc<McpServiceHandle>) -> Self {
        Self {
            name: prefixed_name(server, "read_resource"),
            service: service.clone(),
        }
    }
}

#[derive(Deserialize, JsonSchema)]
struct ReadResourceArgs {
    /// Resource uri, exactly as list_resources printed it (a template needs its
    /// placeholders filled in first).
    uri: String,
}

#[async_trait]
impl Tool for ReadResource {
    fn name(&self) -> &str {
        &self.name
    }

    fn description(&self) -> &str {
        "Read one resource from this MCP server by uri"
    }

    fn input_schema(&self) -> Value {
        schema_for::<ReadResourceArgs>()
    }

    fn prompt(&self) -> &str {
        "Read one resource (a file, a document, a record) from an MCP server.\n\
         **When to use**: after list_resources showed the uri you need.\n\
         Text comes back as text. Binary content is saved to a file in the session \
         directory and reported by path — read it with read_file if you need it."
    }

    fn summary(&self, args: &Value, _result: &ToolResult) -> String {
        format!(
            "读取 MCP 资源 {}",
            args.get("uri").and_then(Value::as_str).unwrap_or("")
        )
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> ToolResult {
        let args: ReadResourceArgs = match parse_tool_args(args) {
            Ok(args) => args,
            Err(error) => return ToolResult::error(error),
        };
        let request = ReadResourceRequestParam { uri: args.uri };
        let read = within(
            self.service.timeouts().call,
            "resources/read",
            self.service.request("resources/read", |service| {
                let request = request.clone();
                async move { service.read_resource(request).await }
            }),
        )
        .await;
        let contents = match read {
            Ok(result) => result.contents,
            Err(reason) => return ToolResult::soft_error(reason),
        };
        match render_contents(contents, ctx.artifacts.as_ref()).await {
            Ok(text) => ToolResult::ok(text),
            Err(reason) => ToolResult::soft_error(reason),
        }
    }
}

// ─── 资源体怎么进上下文 ────────────────────────────────────────────

/// 一份资源可能带多段内容，按顺序拼接。
/// prompts 里内嵌的资源也走这里——同一套「什么能进上下文」的规矩
pub(super) async fn render_contents(
    contents: Vec<ResourceContents>,
    artifacts: &dyn ArtifactStore,
) -> Result<String, String> {
    if contents.is_empty() {
        return Err("resources/read 回的内容是空的".to_string());
    }
    let mut rendered = Vec::with_capacity(contents.len());
    for content in contents {
        let text = match content {
            ResourceContents::TextResourceContents { text, .. } => text,
            ResourceContents::BlobResourceContents {
                uri,
                mime_type,
                blob,
                ..
            } => {
                let mime_type = mime_type.as_deref();
                let (path, bytes) = spill_blob(artifacts, &blob, mime_type)
                    .await
                    .map_err(|error| format!("{uri}：{error}"))?;
                format!(
                    "(binary content saved to {} — {bytes} bytes, {}, uri: {uri})",
                    path.display(),
                    mime_type.unwrap_or("unknown mime type"),
                )
            }
        };
        rendered.push(text);
    }
    Ok(rendered.join("\n\n"))
}

/// blob 段落落盘：base64 解码后写进会话工具目录（与超限结果同一处），
/// 只把路径与大小交回去。把 base64 塞进上下文等于拿几千个 token 换一坨
/// 模型读不懂的字符
pub(super) async fn spill_blob(
    artifacts: &dyn ArtifactStore,
    base64_text: &str,
    mime_type: Option<&str>,
) -> Result<(PathBuf, usize), String> {
    let bytes = BASE64
        .decode(base64_text)
        .map_err(|error| format!("内容不是合法的 base64：{error}"))?;
    let path = artifacts
        .put_binary(&bytes, extension_for(mime_type))
        .await
        .map_err(|error| format!("落盘失败：{error}"))?;
    Ok((path, bytes.len()))
}

/// 落盘文件的后缀：按 mime 的子类型取，认不出来的写 bin。后缀有用——
/// 模型拿 read_file 读图片时按它判媒体类型
fn extension_for(mime_type: Option<&str>) -> &'static str {
    match mime_type
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "image/png" => "png",
        "image/jpeg" | "image/jpg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/svg+xml" => "svg",
        "application/pdf" => "pdf",
        "application/json" => "json",
        "text/markdown" => "md",
        "text/plain" => "txt",
        _ => "bin",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(uri: &str, body: &str) -> ResourceContents {
        ResourceContents::TextResourceContents {
            uri: uri.to_string(),
            mime_type: Some("text/plain".to_string()),
            text: body.to_string(),
            meta: None,
        }
    }

    fn blob(uri: &str, raw: &[u8], mime_type: &str) -> ResourceContents {
        ResourceContents::BlobResourceContents {
            uri: uri.to_string(),
            mime_type: Some(mime_type.to_string()),
            blob: BASE64.encode(raw),
            meta: None,
        }
    }

    fn session() -> String {
        // 二进制载荷落盘进数据根（session_dir），先把它指到临时目录
        crate::tests::init_test_data_root();
        format!("mcp-resource-test-{}", uuid::Uuid::new_v4().simple())
    }

    fn store(session: &str) -> crate::agent::sessions::artifact_store::SessionArtifactStore {
        crate::agent::sessions::artifact_store::SessionArtifactStore::new(session)
    }

    /// 文本资源原样进上下文；多段内容按顺序拼起来
    #[tokio::test]
    async fn text_contents_are_returned_as_they_are() {
        assert_eq!(
            render_contents(
                vec![text("wem://doc/1", "第一段"), text("wem://doc/2", "第二段")],
                &store(&session())
            )
            .await,
            Ok("第一段\n\n第二段".to_string())
        );
    }

    /// 二进制资源落盘，上下文里只留路径与大小
    #[tokio::test]
    async fn blob_contents_land_in_a_file_instead_of_the_context() {
        let session = session();
        let store = store(&session);

        let rendered = render_contents(vec![blob("wem://blob", b"payload", "image/png")], &store)
            .await
            .expect("blob 应落盘");

        assert!(
            !rendered.contains("cGF5bG9hZA"),
            "base64 不该进上下文: {rendered}"
        );
        assert!(rendered.contains("7 bytes"), "{rendered}");
        assert!(rendered.contains("image/png"), "{rendered}");
        let path = rendered
            .strip_prefix("(binary content saved to ")
            .and_then(|rest| rest.split(" — ").next())
            .expect("路径要写在结果里");
        assert!(path.ends_with(".png"), "后缀按 mime 取: {path}");
        assert_eq!(tokio::fs::read(path).await.unwrap(), b"payload");

        let _ = tokio::fs::remove_dir_all(wem_layout::session_dir(&session)).await;
    }

    /// 解不开的 base64 是失败，不是一份数字节的文件
    #[tokio::test]
    async fn broken_base64_fails_the_read() {
        let session = session();
        let store = store(&session);
        let broken = ResourceContents::BlobResourceContents {
            uri: "wem://blob".to_string(),
            mime_type: None,
            blob: "!!!!".to_string(),
            meta: None,
        };
        let error = render_contents(vec![broken], &store)
            .await
            .expect_err("坏 base64 必须报错");
        assert!(
            error.starts_with("wem://blob：内容不是合法的 base64"),
            "{error}"
        );
    }

    /// 同一份字节写两遍得到两个文件，谁也不覆盖谁
    #[tokio::test]
    async fn save_binary_never_reuses_a_path() {
        let session = session();
        let store = crate::agent::sessions::artifact_store::SessionArtifactStore::new(&session);
        let first = store.put_binary(b"a", "bin").await.unwrap();
        let second = store.put_binary(b"b", "bin").await.unwrap();
        assert_ne!(first, second);
        let _ = tokio::fs::remove_dir_all(wem_layout::session_dir(&session)).await;
    }
}
