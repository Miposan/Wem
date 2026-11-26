//! 能力面：server 声明了什么，就装什么工具
//!
//! initialize 的结果里 server 自报能力面：tools 是默认面，resources 与 prompts
//! 是可选的。没声明的面不装工具——否则模型手里会多出一个调用必失败的
//! list_resources，那是噪声，不是能力。
//!
//! 一个 server 的工具集合 = 声明了的能力面对应的导航工具 + 远端 tools/list 的
//! 每个工具。两份都叫 prefixed_name 那个名字时保留导航工具（理由见 build_tools）。

use std::borrow::Cow;
use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use rmcp::model::{PaginatedRequestParam, ServerCapabilities};

use crate::agent::permission::ToolVerdict;
use crate::agent::tools::{Tool, ToolContext, ToolResult};

use super::transport::{McpServiceHandle, within};
use super::{pagination, prompts, resources};

// ─── 声明面 ────────────────────────────────────────────────────────

/// server 声明的两个可选能力面。tools 面不在这里：任何 server 都能答
/// tools/list，声明与否都按它走
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct DeclaredCapabilities {
    pub(super) resources: bool,
    pub(super) prompts: bool,
}

impl DeclaredCapabilities {
    /// 只认「声明了没有」，不认能力对象里的细节（subscribe、listChanged）：
    /// 它们影响 server 会不会推送，不影响客户端有没有这套工具
    fn from_server(capabilities: &ServerCapabilities) -> Self {
        Self {
            resources: capabilities.resources.is_some(),
            prompts: capabilities.prompts.is_some(),
        }
    }
}

/// 一次发现的结果：这个 server 的能力面 + 远端工具清单
pub(super) struct Catalog {
    capabilities: DeclaredCapabilities,
    tools: Vec<DiscoveredTool>,
}

impl Catalog {
    /// 远端工具条数（装配前记一笔日志用）
    pub(super) fn remote_tool_count(&self) -> usize {
        self.tools.len()
    }
}

/// 一次发现：读当前连接上 server 自报的能力面，再把 tools/list 翻完
pub(super) async fn discover(handle: &Arc<McpServiceHandle>) -> Result<Catalog, String> {
    let capabilities = DeclaredCapabilities::from_server(&handle.peer_capabilities().await?);
    let tools = within(handle.timeouts().discover, "tools/list", list_tools(handle)).await?;
    Ok(Catalog {
        capabilities,
        tools,
    })
}

async fn list_tools(handle: &Arc<McpServiceHandle>) -> Result<Vec<DiscoveredTool>, String> {
    let tools = pagination::collect("tools/list", |cursor| {
        let handle = handle.clone();
        async move {
            let result = handle
                .request("tools/list", |service| {
                    let params = PaginatedRequestParam {
                        cursor: cursor.clone(),
                    };
                    async move { service.list_tools(Some(params)).await }
                })
                .await?;
            Ok((result.tools, result.next_cursor))
        }
    })
    .await?;
    Ok(tools.into_iter().map(discovered_tool).collect())
}

fn discovered_tool(tool: rmcp::model::Tool) -> DiscoveredTool {
    DiscoveredTool {
        original_name: tool.name.to_string(),
        description: tool
            .description
            .map(|d: Cow<'static, str>| d.to_string())
            .unwrap_or_default(),
        input_schema: serde_json::Value::Object((*tool.input_schema).clone()),
        destructive: tool
            .annotations
            .as_ref()
            .and_then(|a| a.destructive_hint)
            .unwrap_or(false),
        read_only: tool
            .annotations
            .as_ref()
            .and_then(|a| a.read_only_hint)
            .unwrap_or(false),
    }
}

// ─── 工具装配 ──────────────────────────────────────────────────────

/// 一个 server 的整套工具，以及与工具一一对应的静态风险提示。
///
/// 导航工具排在前面：它们是我们按能力面接上的入口，远端工具撞名时留它们。
/// 撞名只跳过远端那一个并留痕，不整组拒装——server 自己起了个叫 list_resources
/// 的工具是它的事，不该让一个基本可用的 server 变成完全不可用
pub(super) fn build_tools(
    server: &str,
    handle: &Arc<McpServiceHandle>,
    catalog: Catalog,
) -> (Vec<Arc<dyn Tool>>, Vec<Option<ToolVerdict>>) {
    let mut entries: Vec<(Arc<dyn Tool>, Option<ToolVerdict>)> = Vec::new();
    if catalog.capabilities.resources {
        entries.push((
            Arc::new(resources::ListResources::new(server, handle)),
            None,
        ));
        entries.push((Arc::new(resources::ReadResource::new(server, handle)), None));
    }
    if catalog.capabilities.prompts {
        entries.push((Arc::new(prompts::ListPrompts::new(server, handle)), None));
        entries.push((Arc::new(prompts::GetPrompt::new(server, handle)), None));
    }
    let navigation: HashSet<String> = entries
        .iter()
        .map(|(tool, _)| tool.name().to_string())
        .collect();

    for info in catalog.tools {
        let prefixed_name = prefixed_name(server, &info.original_name);
        if navigation.contains(&prefixed_name) {
            tracing::warn!(
                "MCP server '{server}' 的工具 '{}' 与能力面工具同名（{prefixed_name}），跳过远端这一个",
                info.original_name
            );
            continue;
        }
        let verdict = destructive_verdict(&prefixed_name, &info);
        entries.push((
            Arc::new(McpTool {
                prefixed_name,
                info,
                service: handle.clone(),
            }),
            verdict,
        ));
    }
    entries.into_iter().unzip()
}

/// 外部工具名规范化：mcp__{server}__{name}。server 名来自配置，进注册表时
/// 就定了，不再规范化；工具名是对方给的，非法字符替换、过长截断加哈希后缀
pub(super) fn prefixed_name(server: &str, original: &str) -> String {
    format!("mcp__{server}__{}", sanitize_name(original))
}

/// 工具名清理：非法字符替换、过长截断加哈希后缀（防不同的长名字截断后撞车）
fn sanitize_name(name: &str) -> String {
    const MAX_LEN: usize = 96;
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.chars().count() <= MAX_LEN {
        return cleaned;
    }
    let short: String = cleaned.chars().take(MAX_LEN).collect();
    let suffix = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        cleaned.hash(&mut h);
        format!("{:x}", h.finish())
    };
    format!("{short}-{}", &suffix[..8.min(suffix.len())])
}

/// 静态判定：destructiveHint 只用于收严——对方声明 destructive 就调用前问
/// 用户；readOnlyHint 不用于放宽。注册时读一次
fn destructive_verdict(
    prefixed_name: &str,
    info: &DiscoveredTool,
) -> Option<crate::agent::permission::ToolVerdict> {
    info.destructive.then(|| ToolVerdict::Confirm {
        reason: "MCP 工具自声明为破坏性操作（destructiveHint）".to_string(),
        allow_key: format!("{prefixed_name}:*"),
    })
}

// ─── 远端工具本体 ──────────────────────────────────────────────────

struct DiscoveredTool {
    original_name: String,
    description: String,
    input_schema: serde_json::Value,
    /// MCP destructiveHint 注解（由对方填，不可验证）——只用于收严：
    /// 为真则调用前问用户
    destructive: bool,
    /// MCP readOnlyHint 注解：为真则该工具可并发（只读在并发批里跑，
    /// 不再一轮里逐个串行等待）
    read_only: bool,
}

struct McpTool {
    prefixed_name: String,
    info: DiscoveredTool,
    service: Arc<McpServiceHandle>,
}

#[async_trait]
impl Tool for McpTool {
    fn name(&self) -> &str {
        &self.prefixed_name
    }

    fn summary(&self, _args: &serde_json::Value, _result: &ToolResult) -> String {
        format!("MCP 调用 {}", self.prefixed_name)
    }

    /// 只读声明可并发（命中并发批，不再逐个串行等待）；缺省按写操作串行
    fn is_concurrency_safe(&self, _: &serde_json::Value) -> bool {
        self.info.read_only
    }

    fn description(&self) -> &str {
        &self.info.description
    }

    fn input_schema(&self) -> serde_json::Value {
        self.info.input_schema.clone()
    }

    fn prompt(&self) -> &str {
        ""
    }

    async fn execute(&self, args: serde_json::Value, _ctx: &ToolContext) -> ToolResult {
        let arguments = match args {
            serde_json::Value::Object(map) => Some(map),
            serde_json::Value::Null => None,
            other => {
                return ToolResult::error(format!(
                    "MCP tool arguments must be a JSON object, got: {}",
                    other
                ));
            }
        };

        let request = rmcp::model::CallToolRequestParam {
            name: Cow::Owned(self.info.original_name.clone()),
            arguments,
        };
        let call = within(
            self.service.timeouts().call,
            "tools/call",
            self.service.request("tools/call", |service| {
                let request = request.clone();
                async move { service.call_tool(request).await }
            }),
        )
        .await;

        let call_result = match call {
            Ok(result) => result,
            Err(reason) => return ToolResult::soft_error(reason),
        };
        let text_parts: Vec<String> = call_result
            .content
            .iter()
            .filter_map(|c| c.raw.as_text().map(|t| t.text.clone()))
            .collect();
        let content = if text_parts.is_empty() {
            serde_json::to_string(&call_result.structured_content)
                .unwrap_or_else(|_| "(no text content)".to_string())
        } else {
            text_parts.join("\n")
        };

        if call_result.is_error.unwrap_or(false) {
            // 远端工具报告的失败结果：给模型标红，不是本地操作错误
            ToolResult::soft_error(content)
        } else {
            ToolResult::ok(content)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::{PromptsCapability, ResourcesCapability};

    #[test]
    fn capability_faces_come_from_the_initialize_result() {
        let nothing = ServerCapabilities::default();
        assert_eq!(
            DeclaredCapabilities::from_server(&nothing),
            DeclaredCapabilities {
                resources: false,
                prompts: false
            }
        );

        let resources_only = ServerCapabilities {
            resources: Some(ResourcesCapability::default()),
            ..ServerCapabilities::default()
        };
        assert_eq!(
            DeclaredCapabilities::from_server(&resources_only),
            DeclaredCapabilities {
                resources: true,
                prompts: false
            }
        );

        let both = ServerCapabilities {
            resources: Some(ResourcesCapability::default()),
            prompts: Some(PromptsCapability::default()),
            ..ServerCapabilities::default()
        };
        assert_eq!(
            DeclaredCapabilities::from_server(&both),
            DeclaredCapabilities {
                resources: true,
                prompts: true
            }
        );
    }

    #[test]
    fn long_and_odd_tool_names_are_still_usable() {
        assert_eq!(prefixed_name("gh", "create_issue"), "mcp__gh__create_issue");
        assert_eq!(prefixed_name("gh", "fs.read"), "mcp__gh__fs_read");

        let long = "x".repeat(200);
        let sanitized = prefixed_name("gh", &long);
        // mcp__gh__ + 96 个字符 + - + 8 位哈希
        assert_eq!(sanitized.chars().count(), 9 + 96 + 9);
        // 不同的长名字截断后不能撞在一起
        assert_ne!(sanitized, prefixed_name("gh", &format!("{long}y")));
    }
}
