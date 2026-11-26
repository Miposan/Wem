//! 工具的模型可见规格与所属应用。

use crate::agent::provider::ToolDef;
use crate::agent::source_id::SourceId;
use serde::{Deserialize, Serialize};

/// 来源的控制面状态。当前由注册表与配置派生，后续 Provider 可扩展。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceStatus {
    Ready,
    NeedsConfig,
}

impl SourceStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ready => "Ready",
            Self::NeedsConfig => "NeedsConfig",
        }
    }
}

/// operation 在目录中的小投影，不包含完整 schema。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOperationView {
    pub name: String,
    pub overview: String,
    pub available: bool,
    pub unavailable_reason: Option<String>,
}

/// 给 Agent / 客户端查询的来源投影。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceView {
    pub id: SourceId,
    pub title: String,
    pub overview: String,
    pub status: SourceStatus,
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
