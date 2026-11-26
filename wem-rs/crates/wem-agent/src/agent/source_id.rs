//! 工具来源的稳定标识。工具域和任务域都用它，谁也不属于

use serde::{Deserialize, Serialize};

/// 稳定来源标识。一个来源可以带多个模型可调用的操作。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SourceId(String);

impl SourceId {
    /// 内置来源的前缀。来源名只有一个家（注册处的 SourceId::builtin），
    /// 判断「是不是内置」也从这里取，不许别处再抄一份名字清单
    pub(crate) const BUILTIN_PREFIX: &str = "builtin:";

    pub fn builtin(name: impl Into<String>) -> Self {
        Self(format!("{}{}", Self::BUILTIN_PREFIX, name.into()))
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

#[cfg(test)]
mod tests {
    use super::SourceId;
    use wem_protocol::config::{McpServerConfig, validate_mcp_servers};

    fn mcp_server(name: &str) -> McpServerConfig {
        serde_json::from_value(serde_json::json!({ "name": name, "command": "npx" }))
            .expect("最小 stdio server 能解析")
    }

    /// agent.mcp.status 的键取 SourceId 的尾段（mcp:{server} 的 server），配置里
    /// 的名字要能原样还原：校验把冒号挡在落盘前，两边才对得上；带冒号的名字
    /// 会把失败原因挂到别人的键上
    #[test]
    fn validated_mcp_names_survive_the_source_id_round_trip() {
        for name in ["zhipu", "my-server", "github.enterprise", "s1"] {
            assert_eq!(validate_mcp_servers(&[mcp_server(name)]), Ok(()), "{name}");
            assert_eq!(SourceId::mcp(name).local_name(), name);
        }

        let error = validate_mcp_servers(&[mcp_server("a:b")]).expect_err("名字含 : 必须被拒");
        assert!(error.contains("不能含 :"), "{error}");
    }
}
