//! Tools — 业务侧的具体工具与外部来源
//!
//! 工具平台（Tool trait、声明面、结果形状、注册表、执行门、审批）在
//! wem-agent-core；这里只放用平台写出来的具体工具：builtin（内置工具）与
//! mcp（外部来源的客户端）。平台不认识任何具体工具——装配期由会话侧调
//! builtin::register 把内置工具注册进去。
//!
//! 名字仍从这里转出：wem_agent::agent::tools::X 对调用方不变（平台的项经
//! 下面的 glob 从内核转出）。

pub mod builtin;
pub(crate) mod capabilities;
pub mod mcp;
pub(crate) mod shared;

pub(crate) use capabilities::{ToolCapabilities, ToolContextCapabilities};
pub(crate) use shared::{paths, source_disclosure};

pub use wem_agent_core::agent::tools::*;

// 外部来源挂在会话层：daemon 的 mcp_align 与配置校验按原路径从这里取
pub use mcp::{McpRegistry, McpServerConfig};

#[cfg(test)]
mod tests {
    use super::*;

    /// 装配后的注册表：内置工具按会话装配的方式注册进来
    fn assembled_registry() -> ToolRegistry {
        let registry = ToolRegistry::new();
        builtin::register(&registry);
        registry
    }

    /// 工具的 JSON Schema 必须自洽：凡是出现 $ref 的地方，被引用的定义都要
    /// 能在同一份 schema 里按 JSON Pointer 找到。服务端按引用解析——缺
    /// definitions 段就是硬 400（ask_user 的 QuestionArg 曾让整轮对话起不来，
    /// 线上表现成「切换模型后报 Pointer '/definitions/QuestionArg' does not exist」：
    /// 宽松的服务端放行、严格的直接拒，坏 schema 一直躺在请求里）
    #[test]
    fn tool_schemas_are_self_contained() {
        let registry = assembled_registry();
        let names = registry.all_names();
        assert!(!names.is_empty(), "注册表为空，测试没意义");
        for name in names {
            let Some(entry) = registry.get(&name) else {
                continue;
            };
            let schema = &entry.spec.input_schema;
            for r in collect_refs(schema) {
                let ptr = r.strip_prefix('#').unwrap_or(&r).to_string();
                assert!(
                    schema.pointer(&ptr).is_some(),
                    "工具 {name} 的 schema 引用了不存在的 {r}"
                );
            }
        }
    }

    /// 内联之后工具 schema 里不该再出现 $ref：这份 schema 要发给多家 provider
    /// 兼容接口，引用解析各家不一（递归类型仍会留引用——真出现时这条测试会提醒
    /// 你确认服务端吃得下，并回到「序列化整个 RootSchema」那条兜底）
    #[test]
    fn tool_schemas_carry_no_references() {
        let registry = assembled_registry();
        for name in registry.all_names() {
            let Some(entry) = registry.get(&name) else {
                continue;
            };
            let refs = collect_refs(&entry.spec.input_schema);
            assert!(refs.is_empty(), "工具 {name} 仍在发引用: {refs:?}");
        }
    }

    /// 嵌套参数必须真的平铺进同一份 schema：坏 schema 的形态正是「引用还在、
    /// 定义没了」，这条盯住内联的结果（ask_user 的 questions[].header）
    #[test]
    fn nested_args_are_inlined_into_the_schema() {
        let registry = assembled_registry();
        let entry = registry.get("ask_user").expect("ask_user 应在注册表里");
        let schema = &entry.spec.input_schema;
        let item = schema
            .pointer("/properties/questions/items")
            .expect("questions 的元素 schema 应在同一份文档里");
        assert!(
            item.pointer("/properties/header").is_some(),
            "元素属性应内联，实际: {item}"
        );
        assert!(item.pointer("/properties/options").is_some());
    }

    /// 可选来源默认只可发现、不声明；核心工具不受影响
    #[test]
    fn optional_sources_are_discoverable_but_not_declared_by_default() {
        let registry = assembled_registry();
        crate::tests::install_optional_source(&registry, "demo", "mcp__demo__probe");
        let set = AgentToolSet::resolve(
            &registry,
            &registry.all_names(),
            &[],
            &[],
            crate::agent::context::ContextPolicy::default().tool_schema_budget,
        );

        assert!(set.contains("read_file"));
        assert!(set.contains("source_list"));
        assert!(!set.contains("mcp__demo__probe"));
        assert!(set.discoverable_source_ids().contains("mcp:demo"));
    }

    fn collect_refs(v: &serde_json::Value) -> Vec<String> {
        let mut out = Vec::new();
        match v {
            serde_json::Value::Object(map) => {
                for (k, val) in map {
                    if k == "$ref" {
                        if let Some(s) = val.as_str() {
                            out.push(s.to_string());
                        }
                    } else {
                        out.extend(collect_refs(val));
                    }
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    out.extend(collect_refs(item));
                }
            }
            _ => {}
        }
        out
    }
}
