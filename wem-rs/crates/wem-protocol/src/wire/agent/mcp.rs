//! MCP 来源的最近一次连接失败原因（agent.mcp.status）。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// 键是 server 名，不是来源 id：设置界面按 server 名列配置项，两边的键要对得上，
/// 用户才知道「这一项为什么不可用」。没有失败的 server 不出现。
///
/// ts-rs 默认把 map 的键值映射成「值可能缺席」，那是它看不到键的来源；这里的键
/// 就是现存 server 名，值一律是那句话，所以按实际情况声明成 Record。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct McpStatus {
    #[ts(type = "Record<string, string>")]
    pub failures: BTreeMap<String, String>,
}
