//! ToolRegistry — 工具来源与 operation 注册表
//!
//! 「必须提供哪些能力」做进注册入口的泛型约束：
//! - register_in    普通工具，必须声明所属来源
//! - register_fs    文件工具（必须实现 FsTool，交出路径）
//! - register_shell 命令工具（必须实现 ShellTool，交出命令）
//!
//! 持有进程当前安装的全部工具，并提供按名称读取。
//! 执行资源由 runtime 装配并注入，工具目录不负责创建它们。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use super::{
    interface::{FsTool, ShellTool, Tool},
    spec::{SourceStatus, SourceView, ToolOperationView, ToolSpec},
};
use crate::agent::permission::ToolVerdict;
use crate::agent::source_id::SourceId;

/// 工具执行形态。普通工具没有路径/命令事实；文件和命令工具在注册入口
/// 由类型约束强制交出对应事实面。
#[derive(Clone)]
pub(crate) enum ToolHandler {
    Plain(Arc<dyn Tool>),
    Fs(Arc<dyn FsTool>),
    Shell(Arc<dyn ShellTool>),
}

impl ToolHandler {
    fn tool(&self) -> &dyn Tool {
        match self {
            Self::Plain(tool) => tool.as_ref(),
            Self::Fs(tool) => tool.as_ref(),
            Self::Shell(tool) => tool.as_ref(),
        }
    }
}

/// 一个 operation 的注册条目：归属来源、执行形态、安装来源和统一规格。
#[derive(Clone)]
pub(crate) struct ToolEntry {
    /// 归属来源。运行时注入的协议操作不属于任何来源，因此这里可以为空。
    pub(crate) source: Option<SourceId>,
    pub(crate) handler: ToolHandler,
    pub(crate) origin: ToolOrigin,
    /// 外部来源给出的静态风险提示；只作为检查引擎输入。
    pub(crate) provider_verdict: Option<ToolVerdict>,
    /// 注册时生成一次的统一规格，目录、披露和执行声明共用。
    pub(crate) spec: ToolSpec,
}

impl ToolEntry {
    pub(crate) fn tool(&self) -> &dyn Tool {
        self.handler.tool()
    }

    pub(crate) fn path_targets(
        &self,
        args: &serde_json::Value,
        working_dir: &std::path::Path,
    ) -> Vec<std::path::PathBuf> {
        match &self.handler {
            ToolHandler::Fs(tool) => tool.path_targets(args, working_dir),
            ToolHandler::Plain(_) | ToolHandler::Shell(_) => Vec::new(),
        }
    }

    pub(crate) fn command_target(&self, args: &serde_json::Value) -> Option<String> {
        match &self.handler {
            ToolHandler::Shell(tool) => tool.command_target(args),
            ToolHandler::Plain(_) | ToolHandler::Fs(_) => None,
        }
    }

    pub(crate) fn provider_verdict(&self) -> Option<&ToolVerdict> {
        self.provider_verdict.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tools::{ToolContext, ToolResult};

    struct DummyTool(&'static str);

    #[async_trait::async_trait]
    impl Tool for DummyTool {
        fn name(&self) -> &str {
            self.0
        }
        fn description(&self) -> &str {
            "test tool"
        }
        fn input_schema(&self) -> serde_json::Value {
            serde_json::json!({})
        }
        fn summary(&self, _: &serde_json::Value, _: &ToolResult) -> String {
            "dummy".to_string()
        }
        async fn execute(&self, _: serde_json::Value, _: &ToolContext) -> ToolResult {
            ToolResult::ok("ok")
        }
    }

    /// 带别名的探针工具：别名由工具自己声明（Tool::aliases）
    struct AliasedTool {
        name: &'static str,
        aliases: &'static [&'static str],
    }

    #[async_trait::async_trait]
    impl Tool for AliasedTool {
        fn name(&self) -> &str {
            self.name
        }
        fn description(&self) -> &str {
            "aliased"
        }
        fn input_schema(&self) -> serde_json::Value {
            serde_json::json!({})
        }
        fn aliases(&self) -> &'static [&'static str] {
            self.aliases
        }
        fn summary(&self, _: &serde_json::Value, _: &ToolResult) -> String {
            "aliased".to_string()
        }
        async fn execute(&self, _: serde_json::Value, _: &ToolContext) -> ToolResult {
            ToolResult::ok("ok")
        }
    }

    /// 别名命中规范名：模型写 read 解析到 read_file，拼写差异（Read）也认；
    /// 注册表里没有的名字仍然剔除
    #[test]
    fn alias_resolves_to_the_canonical_name() {
        let registry = ToolRegistry::new();
        assert_eq!(
            registry.aliases().get("read").map(String::as_str),
            Some("read_file")
        );
        assert_eq!(
            registry.canonicalize_names(&["Read".into(), "rg".into(), "nope".into()]),
            ["read_file", "grep"]
        );
    }

    /// 别名撞上别人的规范名、或两个工具声明同一个别名，注册失败并点名双方，
    /// 整批不装——静默的话，模型写 read 会跑到别的工具上
    #[test]
    fn alias_conflicts_are_rejected_at_registration() {
        let registry = ToolRegistry::new();
        let error = registry
            .replace_mcp_tools(
                "a",
                vec![Arc::new(AliasedTool {
                    name: "mcp__a__x",
                    aliases: &["read"],
                })],
                vec![None],
            )
            .expect_err("别名撞上 read_file 的规范名");
        assert!(
            error.contains("mcp__a__x") && error.contains("read_file"),
            "错误要点名双方: {error}"
        );

        let error = registry
            .replace_mcp_tools(
                "a",
                vec![
                    Arc::new(AliasedTool {
                        name: "mcp__a__x",
                        aliases: &["zzz"],
                    }),
                    Arc::new(AliasedTool {
                        name: "mcp__a__y",
                        aliases: &["zzz"],
                    }),
                ],
                vec![None, None],
            )
            .expect_err("两个工具声明同一个别名");
        assert!(
            error.contains("mcp__a__x") && error.contains("mcp__a__y") && error.contains("zzz"),
            "错误要点名双方与撞上的别名: {error}"
        );
        assert!(registry.get("mcp__a__x").is_none(), "撞了整批不装");
    }

    #[test]
    fn registry_tracks_builtin_and_mcp_origins() {
        let registry = ToolRegistry::new();
        assert_eq!(registry.origin("read_file"), Some(ToolOrigin::BuiltIn));
        assert!(registry.origins().contains(&ToolOrigin::BuiltIn));

        let before = registry.generation();
        registry
            .replace_mcp_tools(
                "github",
                vec![Arc::new(DummyTool("mcp__github__create_issue"))],
                vec![None],
            )
            .unwrap();
        let after = registry.generation();
        assert!(after > before, "外部工具注册必须生成新 generation");
        assert_eq!(
            registry.origin("mcp__github__create_issue"),
            Some(ToolOrigin::Mcp {
                server: "github".into()
            })
        );
        let entry = registry.get("mcp__github__create_issue").unwrap();
        assert_eq!(
            entry.origin,
            ToolOrigin::Mcp {
                server: "github".into()
            }
        );
        assert_eq!(
            registry.source_operations(&SourceId::mcp("github")),
            vec!["mcp__github__create_issue"]
        );
    }

    #[test]
    fn replacing_mcp_origin_removes_old_tools_atomically() {
        let registry = ToolRegistry::new();
        registry
            .replace_mcp_tools(
                "github",
                vec![Arc::new(DummyTool("mcp__github__old"))],
                vec![None],
            )
            .unwrap();
        registry
            .replace_mcp_tools(
                "github",
                vec![Arc::new(DummyTool("mcp__github__new"))],
                vec![None],
            )
            .unwrap();

        assert!(registry.get("mcp__github__old").is_none());
        assert!(registry.get("mcp__github__new").is_some());
        assert_eq!(
            registry
                .origins()
                .into_iter()
                .filter(|origin| matches!(origin, ToolOrigin::Mcp { .. }))
                .count(),
            1,
            "同名 server 只能有一个当前工具集合"
        );
    }

    #[test]
    fn mcp_replacement_rejects_mismatched_verdicts() {
        let registry = ToolRegistry::new();
        let err = registry
            .replace_mcp_tools(
                "github",
                vec![Arc::new(DummyTool("mcp__github__tool"))],
                Vec::new(),
            )
            .expect_err("工具与判定数量不一致必须失败");
        assert!(err.contains("differ in length"));
        assert!(registry.get("mcp__github__tool").is_none());
    }

    #[test]
    fn mcp_replacement_rejects_collisions_before_mutating() {
        let registry = ToolRegistry::new();
        let err = registry
            .replace_mcp_tools("github", vec![Arc::new(DummyTool("read_file"))], vec![None])
            .expect_err("外部工具不能覆盖其他来源的同名工具");
        assert!(err.contains("conflicts"));
        assert_eq!(registry.origin("read_file"), Some(ToolOrigin::BuiltIn));

        let err = registry
            .replace_mcp_tools(
                "github",
                vec![
                    Arc::new(DummyTool("mcp__github__same")),
                    Arc::new(DummyTool("mcp__github__same")),
                ],
                vec![None, None],
            )
            .expect_err("同一来源不能声明两个同名工具");
        assert!(err.contains("duplicate"));
    }

    #[test]
    fn empty_mcp_replacement_removes_the_origin() {
        let registry = ToolRegistry::new();
        registry
            .replace_mcp_tools(
                "github",
                vec![Arc::new(DummyTool("mcp__github__tool"))],
                vec![None],
            )
            .unwrap();
        registry
            .replace_mcp_tools("github", Vec::new(), Vec::new())
            .unwrap();

        assert!(registry.get("mcp__github__tool").is_none());
        assert!(!registry.origins().contains(&ToolOrigin::Mcp {
            server: "github".into()
        }));
    }

    /// 没装成的来源（今天只有 MCP）没有工具条目：目录要能报出原因，
    /// 状态是待配置，operation 清单为空；清掉原因后它就从目录里消失
    #[test]
    fn failed_source_is_listed_with_its_reason() {
        let registry = ToolRegistry::new();
        let github = SourceId::mcp("github");
        // 没人交代过它没装成时，它不在目录里
        assert!(registry.source_view(&github).is_none());

        registry.set_source_failure(&github, Some("缺环境变量 GITHUB_TOKEN".to_string()));

        assert_eq!(
            registry.source_view(&github),
            Some(SourceView {
                id: github.clone(),
                title: "Github".to_string(),
                overview: "0 operations".to_string(),
                status: SourceStatus::NeedsConfig,
                detail: Some("缺环境变量 GITHUB_TOKEN".to_string()),
                operations: Vec::new(),
            })
        );
        assert!(
            registry.source_views().iter().any(|view| view.id == github),
            "失败来源要出现在目录里"
        );

        // 装成了就清掉原因，目录里随之消失
        registry.set_source_failure(&github, None);
        assert!(registry.source_view(&github).is_none());
    }

    #[test]
    fn handler_shape_follows_registration_entry() {
        let registry = ToolRegistry::new();

        let plain = registry.get("current_time").unwrap();
        assert!(matches!(plain.handler, ToolHandler::Plain(_)));
        assert_eq!(plain.origin, ToolOrigin::BuiltIn);
        assert!(
            plain
                .path_targets(&serde_json::json!({}), std::path::Path::new("."))
                .is_empty()
        );
        assert!(plain.command_target(&serde_json::json!({})).is_none());

        let fs = registry.get("write_file").unwrap();
        assert!(matches!(fs.handler, ToolHandler::Fs(_)));
        assert!(fs.command_target(&serde_json::json!({})).is_none());

        let shell = registry.get("shell_exec").unwrap();
        assert!(matches!(shell.handler, ToolHandler::Shell(_)));
        assert!(
            shell
                .path_targets(&serde_json::json!({}), std::path::Path::new("."))
                .is_empty()
        );
    }

    #[test]
    fn builtin_operations_are_grouped_by_source() {
        let registry = ToolRegistry::new();
        assert_eq!(
            registry.source_operations(&SourceId::builtin("filesystem")),
            vec!["apply_patch", "read_file", "write_file"]
        );
        assert_eq!(
            registry.source_operations(&SourceId::builtin("search")),
            vec!["glob", "grep"]
        );
        assert_eq!(
            registry.source_operations(&SourceId::builtin("shell")),
            vec!["shell_exec"]
        );

        let read_file = registry.get("read_file").unwrap();
        assert_eq!(
            read_file.source.as_ref(),
            Some(&SourceId::builtin("filesystem"))
        );
        assert!(!read_file.spec.overview.is_empty());
        assert_eq!(read_file.spec.model_def().name, "read_file");
    }

    #[test]
    fn every_operation_has_a_complete_spec() {
        let registry = ToolRegistry::new();
        for name in registry.all_names() {
            let entry = registry.get(&name).expect("名称必须能取回条目");
            assert_eq!(entry.spec.name, name);
            assert!(!entry.spec.overview.trim().is_empty(), "{name} 缺少概述");
            assert!(
                !entry.spec.description.trim().is_empty(),
                "{name} 缺少用途说明"
            );
            assert!(
                entry.spec.input_schema.is_object(),
                "{name} 的参数声明必须是 JSON 对象"
            );
        }
    }

    #[tokio::test]
    async fn shared_registry_supports_live_mcp_replacement() {
        let registry = Arc::new(ToolRegistry::new());
        let mut changes = registry.subscribe_changes();
        let before = registry.generation();

        registry
            .replace_mcp_tools(
                "live",
                vec![Arc::new(DummyTool("mcp__live__probe"))],
                vec![None],
            )
            .unwrap();
        assert!(registry.get("mcp__live__probe").is_some());
        assert_eq!(changes.recv().await.unwrap(), before + 1);

        let after_install = registry.generation();
        registry
            .replace_mcp_tools("live", Vec::new(), Vec::new())
            .unwrap();
        assert!(registry.get("mcp__live__probe").is_none());
        assert_eq!(changes.recv().await.unwrap(), after_install + 1);
    }
}

/// 工具来源。来源是工具面的生命周期单位：重建、卸载和权限展示都按它操作。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum ToolOrigin {
    BuiltIn,
    Runtime,
    Mcp { server: String },
    Plugin { id: String },
}

impl ToolOrigin {
    fn key(&self) -> String {
        match self {
            Self::BuiltIn => "builtin".to_string(),
            Self::Runtime => "runtime".to_string(),
            Self::Mcp { server } => format!("mcp:{server}"),
            Self::Plugin { id } => format!("plugin:{id}"),
        }
    }
}

struct RegistryState {
    tools: HashMap<String, ToolEntry>,
    origins: BTreeMap<String, ToolOrigin>,
    /// 别名 → 规范名（两边都已归一）。注册时从各工具的 aliases() 收集，撞了就拒绝
    aliases: BTreeMap<String, String>,
}

/// 从一批工具收集「别名 → 规范名」。两个工具声明同一个别名、或别名撞上别人的
/// 规范名，都拒绝并点名双方：静默的话，模型写 read 会跑到别的工具上，比报错难查十倍
fn collect_aliases(tools: &HashMap<String, ToolEntry>) -> Result<BTreeMap<String, String>, String> {
    let mut canonical: BTreeMap<String, &str> = BTreeMap::new();
    for name in tools.keys() {
        canonical.insert(super::args::normalize_name(name), name);
    }
    let mut aliases = BTreeMap::new();
    for (name, entry) in tools {
        for alias in entry.handler.tool().aliases() {
            let key = super::args::normalize_name(alias);
            if let Some(&owner) = canonical.get(&key) {
                return Err(format!(
                    "工具别名冲突：{name} 的别名 {alias} 撞上 {owner} 的规范名"
                ));
            }
            if let Some(owner) = aliases.get(&key) {
                return Err(format!(
                    "工具别名冲突：{name} 与 {owner} 同时声明了别名 {alias}"
                ));
            }
            aliases.insert(key, name.clone());
        }
    }
    Ok(aliases)
}

pub struct ToolRegistry {
    state: RwLock<RegistryState>,
    /// 每个来源最近一次没装成的原因。与 state 分开管：它不参与工具面计算
    /// （声明面、来源归组和 generation 都不受影响），只在目录投影里露面
    failures: RwLock<BTreeMap<SourceId, String>>,
    /// 每次工具集合变化递增。Step 组装时捕获该值，下一步才允许消费新集合。
    generation: AtomicU64,
    changes: tokio::sync::broadcast::Sender<u64>,
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolRegistry {
    pub fn new() -> Self {
        let (changes, _) = tokio::sync::broadcast::channel(64);
        let reg = Self {
            state: RwLock::new(RegistryState {
                tools: HashMap::new(),
                origins: BTreeMap::from([("builtin".to_string(), ToolOrigin::BuiltIn)]),
                aliases: BTreeMap::new(),
            }),
            failures: RwLock::new(BTreeMap::new()),
            generation: AtomicU64::new(0),
            changes,
        };
        reg.register_filesystem_tools();
        reg.register_search_tools();
        reg.register_shell_tools();
        crate::agent::tools::builtin::current_time::register(&reg);
        // timer：agent 自设的定时唤醒——替代「反复读 task_output」的轮询
        crate::agent::tools::builtin::timer::register(&reg);
        crate::agent::tools::builtin::ask_user::register(&reg);
        crate::agent::tools::builtin::task_list::register(&reg);
        crate::agent::tools::builtin::task_output::register(&reg);
        crate::agent::tools::builtin::task_terminate::register(&reg);
        crate::agent::tools::builtin::source_list::register(&reg);
        crate::agent::tools::builtin::source_get::register(&reg);
        crate::agent::tools::builtin::history_search::register(&reg);
        reg
    }

    pub fn subscribe_changes(&self) -> tokio::sync::broadcast::Receiver<u64> {
        self.changes.subscribe()
    }

    fn register_filesystem_tools(&self) {
        crate::agent::tools::builtin::read_file::register(self);
        crate::agent::tools::builtin::write_file::register(self);
        crate::agent::tools::builtin::apply_patch::register(self);
    }

    fn register_search_tools(&self) {
        // glob/grep 不走 register_fs：搜索根目录不是「要碰的目标文件」，
        // 危险路径检查管写目标；敏感目录的搜索靠 gitignore 感知遍历拦
        crate::agent::tools::builtin::glob::register(self);
        crate::agent::tools::builtin::grep::register(self);
    }

    fn register_shell_tools(&self) {
        crate::agent::tools::builtin::shell_exec::register(self);
    }

    // ─── 三个注册入口：能力面的存在性由签名保证 ─────────────────

    /// 注册到指定应用的普通 operation。
    pub(crate) fn register_in(&self, source: SourceId, tool: Arc<dyn Tool>) {
        self.insert(
            Some(source),
            ToolHandler::Plain(tool),
            ToolOrigin::BuiltIn,
            None,
        );
    }

    /// 注册运行时原生协议操作。操作会进入模型工具面，但不属于任何来源。
    pub(crate) fn register_runtime(&self, tool: Arc<dyn Tool>) {
        self.insert(None, ToolHandler::Plain(tool), ToolOrigin::Runtime, None);
    }

    /// 文件系工具：必须实现 FsTool（交出要碰的路径，危险路径检查靠它）
    pub(crate) fn register_fs<T: FsTool + 'static>(&self, tool: T) {
        self.register_fs_in(SourceId::builtin("filesystem"), tool);
    }

    pub(crate) fn register_fs_in<T: FsTool + 'static>(&self, source: SourceId, tool: T) {
        let tool = Arc::new(tool) as Arc<dyn FsTool>;
        self.insert(
            Some(source),
            ToolHandler::Fs(tool),
            ToolOrigin::BuiltIn,
            None,
        );
    }

    /// shell 工具：必须实现 ShellTool（交出命令——危险判定由执行链
    /// 从命令查识别器，不需要工具自带方法）
    pub(crate) fn register_shell<T: ShellTool + 'static>(&self, tool: T) {
        self.register_shell_in(SourceId::builtin("shell"), tool);
    }

    pub(crate) fn register_shell_in<T: ShellTool + 'static>(&self, source: SourceId, tool: T) {
        let tool = Arc::new(tool) as Arc<dyn ShellTool>;
        self.insert(
            Some(source),
            ToolHandler::Shell(tool),
            ToolOrigin::BuiltIn,
            None,
        );
    }

    /// 注册 MCP 工具。同名 server 的旧集合会先移除，形成一次原子替换。
    pub(crate) fn replace_mcp_tools(
        &self,
        server: &str,
        tools: Vec<Arc<dyn Tool>>,
        verdicts: Vec<Option<ToolVerdict>>,
    ) -> Result<(), String> {
        if tools.len() != verdicts.len() {
            return Err(format!(
                "MCP provider '{server}' tools and verdicts differ in length: {} != {}",
                tools.len(),
                verdicts.len()
            ));
        }

        let origin = ToolOrigin::Mcp {
            server: server.to_string(),
        };
        let mut names = HashSet::new();
        let mut staged = Vec::with_capacity(tools.len());
        for (tool, provider_verdict) in tools.into_iter().zip(verdicts) {
            let spec = tool.spec();
            if spec.name != tool.name() {
                return Err(format!(
                    "MCP provider '{server}' returned a spec name that differs from its tool name"
                ));
            }
            if spec.name.trim().is_empty() || !spec.input_schema.is_object() {
                return Err(format!(
                    "MCP provider '{server}' returned an invalid tool spec for '{}'",
                    spec.name
                ));
            }
            if !names.insert(spec.name.clone()) {
                return Err(format!(
                    "MCP provider '{server}' declares duplicate tool '{}'",
                    spec.name
                ));
            }
            if let Some(existing) = self.get(&spec.name)
                && existing.origin != origin
            {
                return Err(format!(
                    "MCP provider '{server}' tool '{}' conflicts with another source",
                    spec.name
                ));
            }
            staged.push(ToolEntry {
                source: Some(SourceId::mcp(server)),
                handler: ToolHandler::Plain(tool),
                origin: origin.clone(),
                provider_verdict,
                spec,
            });
        }

        let installed = !staged.is_empty();
        let removed = {
            let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
            // 别名先验后写：撞了整批不装，注册表保持原样
            let mut prospective: HashMap<String, ToolEntry> = state
                .tools
                .iter()
                .filter(|(_, entry)| entry.origin != origin)
                .map(|(name, entry)| (name.clone(), entry.clone()))
                .collect();
            for entry in &staged {
                prospective.insert(entry.spec.name.clone(), entry.clone());
            }
            let aliases = collect_aliases(&prospective)?;
            let removed = Self::remove_origin_entries(&mut state, &origin);
            if !staged.is_empty() {
                state.origins.insert(origin.key(), origin.clone());
            }
            for entry in staged {
                state.tools.insert(entry.spec.name.clone(), entry);
            }
            state.aliases = aliases;
            removed
        };
        if removed || installed {
            self.changed();
        }
        Ok(())
    }

    fn insert(
        &self,
        source: Option<SourceId>,
        handler: ToolHandler,
        origin: ToolOrigin,
        provider_verdict: Option<ToolVerdict>,
    ) {
        let spec = handler.tool().spec();
        let name = spec.name.clone();
        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        let previous = state.tools.get(&name).cloned();
        let key = name.clone();
        state.origins.insert(origin.key(), origin.clone());
        state.tools.insert(
            name,
            ToolEntry {
                source,
                handler,
                origin,
                provider_verdict,
                spec,
            },
        );
        // 别名撞了就把刚放进去的条目撤回来，注册表保持原样
        match collect_aliases(&state.tools) {
            Ok(aliases) => state.aliases = aliases,
            Err(error) => {
                match previous {
                    Some(entry) => {
                        state.tools.insert(entry.spec.name.clone(), entry);
                    }
                    None => {
                        state.tools.remove(&key);
                    }
                }
                drop(state);
                // 内置与运行时工具的别名表是编译期定下的：撞了是编程错误，没有
                // 可恢复的处理办法；MCP 来源走 replace_mcp_tools，那边交回 Err
                panic!("{error}");
            }
        }
        drop(state);
        self.changed();
    }

    /// 别名 → 规范名的快照：某个 Step 的工具集按它解析模型写的名字
    pub(crate) fn aliases(&self) -> BTreeMap<String, String> {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .aliases
            .clone()
    }

    /// 把一份工具名清单（例如 spawn_agent 的 tools 参数）归一成注册表里的规范名。
    ///
    /// 为什么需要：清单是模型写的，模型在不同框架的训练下会把读/写叫成
    /// file_read、readFile……直接拿去做集合求交会被静默剔除，子 agent 因此
    /// 丢掉读文件这类工具（实测：一次工具改名之后，只有名字没动过的工具活了下来）。
    /// 归一放在求交之前做，旧写法自愈。注册表里确实没有的名字仍然剔除
    ///（拼写错误 / 已下架）。
    pub(crate) fn canonicalize_names(&self, names: &[String]) -> Vec<String> {
        let state = self.state.read().unwrap_or_else(|e| e.into_inner());
        let all: Vec<String> = state.tools.keys().cloned().collect();
        names
            .iter()
            .filter_map(|name| {
                super::args::resolve_tool_name(name, &all, &state.aliases).map(|(c, _)| c)
            })
            .collect()
    }

    pub(crate) fn get(&self, name: &str) -> Option<ToolEntry> {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .tools
            .get(name)
            .cloned()
    }

    pub fn all_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .tools
            .keys()
            .cloned()
            .collect();
        names.sort_unstable();
        names
    }

    /// 当前安装的应用清单（有序）。
    pub fn source_ids(&self) -> Vec<SourceId> {
        let mut sources: Vec<SourceId> = self
            .state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .tools
            .values()
            .filter_map(|entry| entry.source.clone())
            .collect();
        sources.sort();
        sources.dedup();
        sources
    }

    /// 来源的控制面投影（有序）。状态从注册表和配置派生，不新增存储。
    pub fn source_views(&self) -> Vec<SourceView> {
        let mut sources = self.source_ids();
        // 没装成的来源也要在目录里出现：它没有工具条目，但模型得能查到
        // 这个源为什么不可用
        for source in self.source_failures().into_keys() {
            if !sources.contains(&source) {
                sources.push(source);
            }
        }
        sources.sort();
        sources
            .iter()
            .filter_map(|source| self.source_view(source))
            .collect()
    }

    /// 查询单个来源的状态与 operation 目录。
    pub fn source_view(&self, source: &SourceId) -> Option<SourceView> {
        let specs = self.source_specs(source);
        let operations = specs
            .iter()
            .map(|spec| ToolOperationView {
                name: spec.name.clone(),
                overview: spec.overview.clone(),
            })
            .collect::<Vec<_>>();
        // 一个 operation 都没有的来源只有一种：配置里有、没装成。原因由安装方
        // 交上来（失败清单），查不到凭据就不把它列进目录
        let unavailable = operations.is_empty();
        let detail = if unavailable {
            Some(self.source_failures().get(source).cloned()?)
        } else {
            None
        };
        Some(SourceView {
            id: source.clone(),
            title: title_from_local_name(source.local_name()),
            overview: format!("{} operations", operations.len()),
            status: if unavailable {
                SourceStatus::NeedsConfig
            } else {
                SourceStatus::Ready
            },
            detail,
            operations,
        })
    }

    /// 记下一个来源最近一次的失败原因（None = 这次装成了，原因清掉）。
    /// 安装方逐源更新：只写自己这次真试过的来源，别的来源的原因不该被顺手带走
    pub fn set_source_failure(&self, source: &SourceId, reason: Option<String>) {
        let mut failures = self.failures.write().unwrap_or_else(|e| e.into_inner());
        match reason {
            Some(reason) => {
                failures.insert(source.clone(), reason);
            }
            None => {
                failures.remove(source);
            }
        }
    }

    /// 每个来源最近一次的失败原因（键是来源 id，如 mcp:github）
    pub fn source_failures(&self) -> BTreeMap<SourceId, String> {
        self.failures
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 一个应用提供的 operation 名称（有序）。
    pub fn source_operations(&self, source: &SourceId) -> Vec<String> {
        let mut names: Vec<String> = self
            .state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .tools
            .values()
            .filter(|entry| entry.source.as_ref() == Some(source))
            .map(|entry| entry.spec.name.clone())
            .collect();
        names.sort();
        names
    }

    /// 一个应用的全部 operation 规格，按名称排序，供目录和渐进披露使用。
    pub fn source_specs(&self, source: &SourceId) -> Vec<ToolSpec> {
        let mut specs: Vec<ToolSpec> = self
            .state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .tools
            .values()
            .filter(|entry| entry.source.as_ref() == Some(source))
            .map(|entry| entry.spec.clone())
            .collect();
        specs.sort_by(|a, b| a.name.cmp(&b.name));
        specs
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub fn origins(&self) -> Vec<ToolOrigin> {
        self.state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .origins
            .values()
            .cloned()
            .collect()
    }

    pub fn origin(&self, tool_name: &str) -> Option<ToolOrigin> {
        self.get(tool_name).map(|entry| entry.origin)
    }

    /// 移除一个来源的全部工具。来源本身也移除；空来源不再出现在工具面。
    pub fn remove_origin(&self, origin: &ToolOrigin) {
        let removed = {
            let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
            Self::remove_origin_entries(&mut state, origin)
        };
        if removed {
            self.changed();
        }
    }

    fn remove_origin_entries(state: &mut RegistryState, origin: &ToolOrigin) -> bool {
        let before = state.tools.len();
        state.tools.retain(|_, entry| entry.origin != *origin);
        // 别名跟着工具走：卸载来源后它的别名不能再指向空处（收不回来的冲突也一并解除）
        state
            .aliases
            .retain(|_, target| state.tools.contains_key(target));
        state.origins.remove(&origin.key()).is_some() || before != state.tools.len()
    }

    fn changed(&self) {
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.changes.send(generation);
    }
}

impl super::context::SourceViewSource for ToolRegistry {
    fn source_views(&self) -> Vec<SourceView> {
        ToolRegistry::source_views(self)
    }
}

fn title_from_local_name(local: &str) -> String {
    local
        .split(['-', '_'])
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
