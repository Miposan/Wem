//! 工具的模型可见规格与所属应用。

use crate::agent::provider::ToolDef;
use serde::{Deserialize, Serialize};

/// 稳定应用标识。一个应用可以拥有多个模型可调用 operation。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ToolAppId(String);

impl ToolAppId {
    pub fn builtin(name: impl Into<String>) -> Self {
        Self(format!("builtin:{}", name.into()))
    }

    pub fn mcp(server: impl Into<String>) -> Self {
        Self(format!("mcp:{}", server.into()))
    }

    pub fn plugin(id: impl Into<String>) -> Self {
        Self(format!("plugin:{}", id.into()))
    }

    /// 运行时原生操作。它们必须以工具调用形式发给模型，但不属于工具 App
    /// 目录，也不随 BuiltIn / MCP / Plugin 来源安装或卸载。
    pub fn runtime(name: impl Into<String>) -> Self {
        Self(format!("runtime:{}", name.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// 去掉来源前缀后的本地名：builtin:filesystem -> filesystem。
    pub fn parse(value: &str) -> Option<Self> {
        let (namespace, name) = value.split_once(':')?;
        if matches!(namespace, "builtin" | "mcp" | "plugin" | "runtime") && !name.is_empty() {
            Some(Self(value.to_string()))
        } else {
            None
        }
    }

    pub fn is_runtime(&self) -> bool {
        self.0.starts_with("runtime:")
    }

    pub fn local_name(&self) -> &str {
        self.0
            .rsplit_once(':')
            .map(|(_, name)| name)
            .unwrap_or(&self.0)
    }
}

impl std::fmt::Display for ToolAppId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// App 的控制面状态。当前由注册表与配置派生，后续 Provider 可扩展。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolAppStatus {
    Ready,
    NeedsConfig,
}

impl ToolAppStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ready => "Ready",
            Self::NeedsConfig => "NeedsConfig",
        }
    }
}

/// operation 在 App 目录中的小投影，不包含完整 schema。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolOperationView {
    pub name: String,
    pub overview: String,
    pub available: bool,
    pub unavailable_reason: Option<String>,
}

/// 给 Agent / 客户端查询的 App 投影。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolAppView {
    pub id: ToolAppId,
    pub title: String,
    pub overview: String,
    pub status: ToolAppStatus,
    pub detail: Option<String>,
    pub operations: Vec<ToolOperationView>,
}
/// 一个 operation 的统一描述。注册时生成一次，后续目录、渐进披露和模型
/// 调用契约都从这份规格投影。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub overview: String,
    pub description: String,
    pub input_schema: serde_json::Value,
    pub usage: String,
}

impl ToolSpec {
    pub fn from_parts(
        name: &str,
        description: &str,
        input_schema: serde_json::Value,
        usage: &str,
    ) -> Self {
        Self {
            name: name.to_string(),
            overview: first_sentence(description),
            description: description.to_string(),
            input_schema,
            usage: usage.to_string(),
        }
    }

    pub fn model_def(&self) -> ToolDef {
        ToolDef {
            name: self.name.clone(),
            description: self.description.clone(),
            input_schema: self.input_schema.clone(),
        }
    }
}

fn first_sentence(text: &str) -> String {
    let text = text.trim();
    let end = text
        .char_indices()
        .find(|(_, ch)| matches!(ch, '\n' | '.' | '。'))
        .map(|(i, ch)| i + ch.len_utf8())
        .unwrap_or(text.len());
    text[..end].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_sentence_respects_utf8_boundaries() {
        assert_eq!(first_sentence("读取文件。后续说明"), "读取文件。");
        assert_eq!(first_sentence("Read a file.\nMore"), "Read a file.");
    }
}
