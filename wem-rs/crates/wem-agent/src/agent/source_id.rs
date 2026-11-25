//! 工具来源的稳定标识。工具域和任务域都用它，谁也不属于

use serde::{Deserialize, Serialize};

/// 稳定来源标识。一个来源可以带多个模型可调用的操作。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SourceId(String);

impl SourceId {
    pub fn builtin(name: impl Into<String>) -> Self {
        Self(format!("builtin:{}", name.into()))
    }

    pub fn mcp(server: impl Into<String>) -> Self {
        Self(format!("mcp:{}", server.into()))
    }

    pub fn plugin(id: impl Into<String>) -> Self {
        Self(format!("plugin:{}", id.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn local_name(&self) -> &str {
        self.0
            .rsplit_once(':')
            .map(|(_, name)| name)
            .unwrap_or(&self.0)
    }
}

impl std::fmt::Display for SourceId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
