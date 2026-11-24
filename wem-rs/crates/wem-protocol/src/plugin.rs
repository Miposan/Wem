//! 插件：可安装的能力包。清单、调用、事件这些客户端和服务端之间传的形状。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// 插件的稳定标识。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, TS)]
pub struct PluginId(String);

impl PluginId {
    pub fn from_key(value: impl Into<String>) -> Self {
        Self(value.into())
    }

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
}

impl std::fmt::Display for PluginId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// 插件对模型、客户端或宿主可见。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PluginOperationVisibility {
    Model,
    Client,
    Internal,
}

/// 插件 operation 的并发声明。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", content = "key", rename_all = "snake_case")]
pub enum PluginConcurrency {
    Safe,
    Exclusive,
    Resource(String),
}

/// 一个插件 operation 的模型/客户端可见规格。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct PluginOperationSpec {
    pub name: String,
    pub overview: String,
    pub description: String,
    pub input_schema: serde_json::Value,
    pub usage: String,
    pub visibility: PluginOperationVisibility,
    pub concurrency: PluginConcurrency,
}

/// 插件的静态清单。插件自己负责领域状态，宿主只管理实例和 operation 面。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct PluginManifest {
    pub protocol_version: u32,
    pub id: PluginId,
    pub version: String,
    pub title: String,
    pub overview: String,
    pub operations: Vec<PluginOperationSpec>,
}

/// 插件实例的通用存活状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PluginState {
    Running,
    Stopped,
    Failed,
}

/// operation 的统一完成结果，工具适配器再投影为 ToolResult。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct PluginResult {
    pub content: String,
    pub outcome: PluginResultOutcome,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PluginResultOutcome {
    Ok,
    Error,
    Denied,
    Cancelled,
}

/// operation 接受异步执行时返回的句柄。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct PluginInvocationHandle {
    pub app_id: PluginId,
    pub operation: String,
    pub invocation_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PluginInvokeOutcome {
    Completed { result: PluginResult },
    Accepted { handle: PluginInvocationHandle },
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PluginEvent {
    StateChanged {
        state: PluginState,
    },
    Progress {
        invocation_id: String,
        message: String,
        current: Option<u64>,
        total: Option<u64>,
    },
    Output {
        invocation_id: String,
        text: String,
    },
    Notification {
        invocation_id: Option<String>,
        text: String,
    },
    Completed {
        invocation_id: String,
        result: PluginResult,
    },
    Failed {
        invocation_id: Option<String>,
        message: String,
    },
}
