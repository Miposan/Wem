//! 单个 MCP server 的启动配置
//!
//! 只有形状。合法性校验（名字、形态、url、头名、env 名）在 wem-daemon 的
//! config/validate：规则属于落盘的那一端，非法输入在写文件之前退回表单。

use std::collections::HashMap;

use serde::Deserialize;
use ts_rs::TS;

/// 单个 MCP server 的启动配置
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, TS)]
pub struct McpServerConfig {
    pub name: String,
    /// stdio 形态的命令（url 为空时必填）
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// stdio 形态的子进程环境变量。值支持 ${VAR} 取环境变量，连接时才展开
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// HTTP 形态：Streamable HTTP 端点（Some 时忽略 command/args/env）
    #[serde(default)]
    pub url: Option<String>,
    /// HTTP 形态的额外请求头（托管型 server 的鉴权头等）；stdio 形态忽略。
    /// 值支持 ${VAR} 取环境变量，同样只在建立连接时展开——明文 token 不必落盘
    #[serde(default)]
    pub headers: HashMap<String, String>,
}
