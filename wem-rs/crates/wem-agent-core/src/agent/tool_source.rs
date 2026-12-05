//! ToolSource — 工具来源的稳定身份。工具域和任务域都用它，谁也不属于

use serde::{Deserialize, Serialize};

/// 工具来源的身份（builtin: / mcp: / plugin:）。一个来源可以带多个模型可调用的操作
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ToolSource(String);

impl ToolSource {
    /// 内置来源的前缀。来源名只有一个家（注册处的 ToolSource::builtin），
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

impl std::fmt::Display for ToolSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::ToolSource;

    /// agent.mcp.status 的键取来源标识的尾段（mcp:{server} 的 server）。名字里
    /// 出现冒号就反推不回来（尾段只剩冒号后面那截），失败原因会挂到别人的键上
    /// ——所以 daemon 写配置前把它挡在落盘之前（config/validate 的「名字不能含 :」）
    #[test]
    fn mcp_names_without_a_colon_survive_the_round_trip() {
        for name in ["zhipu", "my-server", "github.enterprise", "s1"] {
            assert_eq!(ToolSource::mcp(name).local_name(), name);
        }
        assert_eq!(
            ToolSource::mcp("a:b").local_name(),
            "b",
            "带冒号的名字反推不回来，这就是校验必须在落盘前挡住它的理由"
        );
    }
}
