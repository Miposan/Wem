//! 接口 — 工具的声明面（Tool 本体 + 两个事实能力面）
//!
//! 声明面分三块：
//! - Tool 本体：所有工具的基座，可选方法全部保守默认
//! - FsTool：文件系工具的能力面，交出要碰的路径（无默认实现，编译器强制）
//! - ShellTool：shell 工具的能力面，交出命令（无默认实现，编译器强制）
//! - 「必须提供」由注册入口的泛型约束收窄（registry 的 register_fs / register_shell）

use std::path::PathBuf;

use async_trait::async_trait;

use super::context::ToolContext;
use super::result::ToolResult;
use super::spec::ToolSpec;

/// 所有 Agent 工具的基座。身份方法（name/description/input_schema）给模型看，
/// summary 给人看（无默认实现，每个工具必须写），其余可选方法全部保守默认。
///
/// 只在 crate 内可见：crate 外（daemon、客户端）拿到的是注册表与规格
///（ToolRegistry / ToolSpec），拿不到工具本体，也就没有「绕过执行门直接调
/// 本体」这条路。crate 内靠 execute 的上下文兜（见 ToolContext::clearance）
#[async_trait]
pub(crate) trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn input_schema(&self) -> serde_json::Value;
    fn prompt(&self) -> &str {
        ""
    }

    /// 名字的其它写法，比较前先小写、去掉分隔符。只做名字容错，不做参数名容错：
    /// 别名只在「名字不同、参数语义相同」时成立（read/cat 对 read_file），参数
    /// 形状不同的工具不许借名（模型的 edit 与 apply_patch 不是一回事）。
    /// 注册时收进注册表的别名表；两个工具撞同一个别名、或别名撞上别人的规范名，
    /// 注册当场失败
    fn aliases(&self) -> &'static [&'static str] {
        &[]
    }

    /// 统一模型可见规格。工具可覆盖以补充标题、摘要和标签；默认值由现有
    /// 声明生成，保证所有内置、MCP 与插件 operation 使用同一格式。
    fn spec(&self) -> ToolSpec {
        ToolSpec::from_parts(
            self.name(),
            self.description(),
            self.input_schema(),
            self.prompt(),
        )
    }

    /// 给人看的界面摘要：这一次干了什么（如「读取 src/foo.rs（120 行）」）。
    /// 随结果事件发给客户端，客户端只管画、不按工具名分支。
    /// 可长可短：一句话为主，apply_patch 可带多行统计。
    fn summary(&self, args: &serde_json::Value, result: &ToolResult) -> String;

    /// 语义校验（可选增强）：schema 管不了的检查，权限判定之前跑
    fn validate_input(&self, _args: &serde_json::Value) -> Result<(), String> {
        Ok(())
    }

    /// 执行本体。只经执行门（runtime 的 tool_gate）调用：上下文里带着权限引擎
    /// 签发的放行凭据，构造不出上下文就调不动它
    async fn execute(&self, args: serde_json::Value, ctx: &ToolContext) -> ToolResult;
}

// ─── 能力面 ────────────────────────────────────────────────

/// 文件系工具的能力面：交出本次调用要碰的路径。
///
/// 路径解析收在这个方法里：工具用同一个 extract + resolve 辅助函数供
/// path_targets 和 execute 共用，判定看到的和执行写到的就是同一条路径。
/// 归一化不做成独立的 normalize(&mut args) 步骤——每个工具的路径字段位置
/// 不同（read_file 在 path 字段、apply_patch 嵌在补丁正文里），通用默认
/// 实现写不出来。
pub(crate) trait FsTool: Tool {
    /// 本次调用要碰的全部路径，已按会话工作目录解析为绝对路径
    fn path_targets(&self, args: &serde_json::Value, working_dir: &std::path::Path)
    -> Vec<PathBuf>;
}

/// shell 工具的能力面：交出命令（供规则匹配与危险识别——判定阶段拿到
/// 命令后查危险识别器，verdict 因此不需要是工具的方法）
pub(crate) trait ShellTool: Tool {
    fn command_target(&self, args: &serde_json::Value) -> Option<String>;
}

// ─── 配套 helper ───────────────────────────────────────────

/// 从 #[derive(JsonSchema)] 的 Args struct 自动生成 input_schema
///
/// 两条保证，缺一不可：
///
/// 1. 子 schema 内联（inline_subschemas）：这份 schema 是发给多家 provider
///    兼容接口的契约，各家对 $ref 与 definitions 的态度不一样——有的自己
///    解析引用、有的原样转给模型、有的直接拒。参数结构都很小，内联成一份平铺
///    的 schema，谁都别去解析引用（递归类型仍会留 $ref，见第 2 条兜底）
/// 2. 序列化整个 RootSchema：schemars 会把 definitions 并进根对象。只序列化
///    内层 root.schema 的话，$ref 留着而 definitions 段丢了——服务端按
///    引用解析就是硬 400（Pointer '/definitions/QuestionArg' does not exist）。
///    内联之后普通嵌套类型不再产生引用，但递归类型仍会，这一步保证它们有定义
///
/// 两条都有测试盯着（tool_schemas_carry_no_references /
/// tool_schemas_are_self_contained）
pub fn schema_for<T: schemars::JsonSchema>() -> serde_json::Value {
    let mut settings = schemars::r#gen::SchemaSettings::default();
    settings.inline_subschemas = true;
    let root = settings.into_generator().into_root_schema_for::<T>();
    serde_json::to_value(&root).unwrap_or_else(|_| serde_json::json!({"type": "object"}))
}

/// 参数反序列化 + 错误翻译成人话。
///
/// serde 原文（"invalid type: integer 1, expected a string at line 1 column 3"）
/// 模型看不全懂；serde_path_to_error 补上字段路径，错误说成
/// 「字段 command 的值：invalid type ...」——模型看到反馈就能改对。
pub fn parse_tool_args<'de, T: serde::Deserialize<'de>>(
    args: serde_json::Value,
) -> Result<T, String> {
    serde_path_to_error::deserialize(args)
        .map_err(|e| format!("字段 {} 的值无效：{}", e.path(), e.inner()))
}

#[cfg(test)]
mod tests {
    use crate::agent::tools::ToolRegistry;

    /// 工具的 JSON Schema 必须自洽：凡是出现 $ref 的地方，被引用的定义都要
    /// 能在同一份 schema 里按 JSON Pointer 找到。服务端按引用解析——缺
    /// definitions 段就是硬 400（ask_user 的 QuestionArg 曾让整轮对话起不来，
    /// 线上表现成「切换模型后报 Pointer '/definitions/QuestionArg' does not exist」：
    /// 宽松的服务端放行、严格的直接拒，坏 schema 一直躺在请求里）
    #[test]
    fn tool_schemas_are_self_contained() {
        let registry = ToolRegistry::new();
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
        let registry = ToolRegistry::new();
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
        let registry = ToolRegistry::new();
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

    /// 递归收集 schema 里所有 $ref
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
