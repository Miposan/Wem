//! AppRegistry — 工具 App 与 operation 注册表
//!
//! 「必须提供哪些能力」做进注册入口的泛型约束：
//! - register_in    普通工具，必须声明所属应用
//! - register_fs    文件工具（必须实现 FsTool，交出路径）
//! - register_shell 命令工具（必须实现 ShellTool，交出命令）
//!
//! 持有进程当前安装的全部工具，并提供按名称读取。
//! 执行资源由 runtime 装配并注入，工具目录不负责创建它们。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use super::{
    FsTool, ShellTool, Tool, ToolAppId, ToolAppStatus, ToolAppView, ToolOperationView, ToolSpec,
};
use crate::agent::permission::ToolVerdict;
use wem_protocol::session::{
    AppConcurrency, AppId, AppManifest, AppOperationSpec, AppOperationVisibility,
};

/// 工具执行形态。普通工具没有路径/命令事实；文件和命令工具在注册入口
/// 由类型约束强制交出对应事实面。
#[derive(Clone)]
pub enum ToolHandler {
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

/// 一个 operation 的注册条目：所属应用、执行形态、安装来源和统一规格。
#[derive(Clone)]
pub struct ToolEntry {
    /// 所属应用。运行时协议操作不属于 App，因此这里可以为空。
    pub app_id: Option<ToolAppId>,
    pub handler: ToolHandler,
    pub origin: ToolOrigin,
    /// 外部来源给出的静态风险提示；只作为检查引擎输入。
    pub provider_verdict: Option<ToolVerdict>,
    /// 注册时生成一次的统一规格，目录、披露和执行声明共用。
    pub spec: ToolSpec,
}

impl ToolEntry {
    pub fn tool(&self) -> &dyn Tool {
        self.handler.tool()
    }

    pub fn path_targets(
        &self,
        args: &serde_json::Value,
        working_dir: &std::path::Path,
    ) -> Vec<std::path::PathBuf> {
        match &self.handler {
            ToolHandler::Fs(tool) => tool.path_targets(args, working_dir),
            ToolHandler::Plain(_) | ToolHandler::Shell(_) => Vec::new(),
        }
    }

    pub fn command_target(&self, args: &serde_json::Value) -> Option<String> {
        match &self.handler {
            ToolHandler::Shell(tool) => tool.command_target(args),
            ToolHandler::Plain(_) | ToolHandler::Fs(_) => None,
        }
    }

    pub fn provider_verdict(&self) -> Option<&ToolVerdict> {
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

    #[test]
    fn registry_tracks_builtin_and_mcp_origins() {
        let registry = AppRegistry::new();
        assert_eq!(registry.origin("file_read"), Some(ToolOrigin::BuiltIn));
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
            registry.app_operations(&ToolAppId::mcp("github")),
            vec!["mcp__github__create_issue"]
        );
    }

    #[test]
    fn replacing_mcp_origin_removes_old_tools_atomically() {
        let registry = AppRegistry::new();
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
        let registry = AppRegistry::new();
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
        let registry = AppRegistry::new();
        let err = registry
            .replace_mcp_tools("github", vec![Arc::new(DummyTool("file_read"))], vec![None])
            .expect_err("外部工具不能覆盖其他来源的同名工具");
        assert!(err.contains("conflicts"));
        assert_eq!(registry.origin("file_read"), Some(ToolOrigin::BuiltIn));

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
        let registry = AppRegistry::new();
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

    #[test]
    fn handler_shape_follows_registration_entry() {
        let registry = AppRegistry::new();

        let plain = registry.get("current_time").unwrap();
        assert!(matches!(plain.handler, ToolHandler::Plain(_)));
        assert_eq!(plain.origin, ToolOrigin::BuiltIn);
        assert!(
            plain
                .path_targets(&serde_json::json!({}), std::path::Path::new("."))
                .is_empty()
        );
        assert!(plain.command_target(&serde_json::json!({})).is_none());

        let fs = registry.get("file_write").unwrap();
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
    fn builtin_operations_are_grouped_by_app() {
        let registry = AppRegistry::new();
        assert_eq!(
            registry.app_operations(&ToolAppId::builtin("filesystem")),
            vec!["apply_patch", "file_read", "file_write"]
        );
        assert_eq!(
            registry.app_operations(&ToolAppId::builtin("search")),
            vec!["glob", "grep"]
        );
        assert_eq!(
            registry.app_operations(&ToolAppId::builtin("shell")),
            vec!["shell_exec"]
        );

        let file_read = registry.get("file_read").unwrap();
        assert_eq!(
            file_read.app_id.as_ref(),
            Some(&ToolAppId::builtin("filesystem"))
        );
        assert!(!file_read.spec.overview.is_empty());
        assert_eq!(file_read.spec.model_def().name, "file_read");
    }

    #[test]
    fn every_operation_has_a_complete_spec() {
        let registry = AppRegistry::new();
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

    #[test]
    fn manifests_expose_versioned_app_operations() {
        let registry = AppRegistry::new();
        let manifests = registry.app_manifests();
        let shell = manifests
            .iter()
            .find(|manifest| manifest.id.as_str() == "builtin:shell")
            .expect("shell app");
        assert_eq!(shell.protocol_version, 1);
        assert_eq!(shell.operations.len(), 1);
        assert_eq!(shell.operations[0].name, "shell_exec");
        assert_eq!(
            shell.operations[0].visibility,
            AppOperationVisibility::Model
        );
        assert_eq!(shell.operations[0].concurrency, AppConcurrency::Exclusive);
    }

    #[tokio::test]
    async fn shared_registry_supports_live_mcp_replacement() {
        let registry = Arc::new(AppRegistry::new());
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
}

pub struct AppRegistry {
    state: RwLock<RegistryState>,
    /// 每次工具集合变化递增。Step 组装时捕获该值，下一步才允许消费新集合。
    generation: AtomicU64,
    changes: tokio::sync::broadcast::Sender<u64>,
}

impl Default for AppRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl AppRegistry {
    pub fn new() -> Self {
        let (changes, _) = tokio::sync::broadcast::channel(64);
        let reg = Self {
            state: RwLock::new(RegistryState {
                tools: HashMap::new(),
                origins: BTreeMap::from([("builtin".to_string(), ToolOrigin::BuiltIn)]),
            }),
            generation: AtomicU64::new(0),
            changes,
        };
        reg.register_filesystem_tools();
        reg.register_search_tools();
        reg.register_shell_tools();
        reg.register_in(
            ToolAppId::builtin("system"),
            Arc::new(super::current_time::CurrentTime),
        );
        reg.register_in(
            ToolAppId::builtin("interaction"),
            Arc::new(super::ask_ops::AskUser),
        );
        super::task_ops::register_all(&reg);
        super::app_ops::register_all(&reg);
        super::history_ops::register_all(&reg);
        // web_fetch 恒注册；web_search 的注册在 set_web_search_config（daemon 注入配置时）
        super::web_ops::register_web_fetch(&reg);
        reg
    }

    pub fn subscribe_changes(&self) -> tokio::sync::broadcast::Receiver<u64> {
        self.changes.subscribe()
    }

    pub fn set_web_search_config(&self, cfg: wem_protocol::config::WebSearchConfig) {
        if let Some(tool) = super::web_ops::WebSearch::from_search_config(&cfg) {
            self.register_in(ToolAppId::builtin("web"), Arc::new(tool));
        }
    }

    fn register_filesystem_tools(&self) {
        self.register_fs(super::file_ops::FileRead);
        self.register_fs(super::file_ops::FileWrite);
        self.register_fs(super::apply_patch::ApplyPatch);
    }

    fn register_search_tools(&self) {
        // glob/grep 不走 register_fs：搜索根目录不是「要碰的目标文件」，
        // 危险路径检查管写目标；敏感目录的搜索靠 gitignore 感知遍历拦
        self.register_in(
            ToolAppId::builtin("search"),
            Arc::new(super::search_ops::Glob),
        );
        self.register_in(
            ToolAppId::builtin("search"),
            Arc::new(super::search_ops::Grep),
        );
    }

    fn register_shell_tools(&self) {
        self.register_shell(super::shell_ops::ShellExec);
    }

    // ─── 三个注册入口：能力面的存在性由签名保证 ─────────────────

    /// 注册到指定应用的普通 operation。
    pub fn register_in(&self, app_id: ToolAppId, tool: Arc<dyn Tool>) {
        self.insert(
            Some(app_id),
            ToolHandler::Plain(tool),
            ToolOrigin::BuiltIn,
            None,
        );
    }

    /// 注册运行时原生协议操作。操作会进入模型工具面，但不属于 App。
    pub fn register_runtime(&self, tool: Arc<dyn Tool>) {
        self.insert(None, ToolHandler::Plain(tool), ToolOrigin::Runtime, None);
    }

    /// 文件系工具：必须实现 FsTool（交出要碰的路径，危险路径检查靠它）
    pub fn register_fs<T: FsTool + 'static>(&self, tool: T) {
        self.register_fs_in(ToolAppId::builtin("filesystem"), tool);
    }

    pub fn register_fs_in<T: FsTool + 'static>(&self, app_id: ToolAppId, tool: T) {
        let tool = Arc::new(tool) as Arc<dyn FsTool>;
        self.insert(
            Some(app_id),
            ToolHandler::Fs(tool),
            ToolOrigin::BuiltIn,
            None,
        );
    }

    /// shell 工具：必须实现 ShellTool（交出命令——危险判定由执行链
    /// 从命令查识别器，不需要工具自带方法）
    pub fn register_shell<T: ShellTool + 'static>(&self, tool: T) {
        self.register_shell_in(ToolAppId::builtin("shell"), tool);
    }

    pub fn register_shell_in<T: ShellTool + 'static>(&self, app_id: ToolAppId, tool: T) {
        let tool = Arc::new(tool) as Arc<dyn ShellTool>;
        self.insert(
            Some(app_id),
            ToolHandler::Shell(tool),
            ToolOrigin::BuiltIn,
            None,
        );
    }

    /// 注册 MCP 工具。同名 server 的旧集合会先移除，形成一次原子替换。
    pub fn replace_mcp_tools(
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
                app_id: Some(ToolAppId::mcp(server)),
                handler: ToolHandler::Plain(tool),
                origin: origin.clone(),
                provider_verdict,
                spec,
            });
        }

        let installed = !staged.is_empty();
        let removed = {
            let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
            let removed = Self::remove_origin_entries(&mut state, &origin);
            if !staged.is_empty() {
                state.origins.insert(origin.key(), origin.clone());
            }
            for entry in staged {
                state.tools.insert(entry.spec.name.clone(), entry);
            }
            removed
        };
        if removed || installed {
            self.changed();
        }
        Ok(())
    }

    fn insert(
        &self,
        app_id: Option<ToolAppId>,
        handler: ToolHandler,
        origin: ToolOrigin,
        provider_verdict: Option<ToolVerdict>,
    ) {
        let spec = handler.tool().spec();
        let name = spec.name.clone();
        let mut state = self.state.write().unwrap_or_else(|e| e.into_inner());
        state.origins.insert(origin.key(), origin.clone());
        state.tools.insert(
            name,
            ToolEntry {
                app_id,
                handler,
                origin,
                provider_verdict,
                spec,
            },
        );
        drop(state);
        self.changed();
    }

    pub fn get(&self, name: &str) -> Option<ToolEntry> {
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
    pub fn app_ids(&self) -> Vec<ToolAppId> {
        let mut apps: Vec<ToolAppId> = self
            .state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .tools
            .values()
            .filter_map(|entry| entry.app_id.clone())
            .collect();
        apps.sort();
        apps.dedup();
        apps
    }

    /// App 的控制面投影（有序）。状态从注册表和配置派生，不新增存储。
    pub fn app_views(&self) -> Vec<ToolAppView> {
        self.app_ids()
            .iter()
            .filter_map(|app_id| self.app_view(app_id))
            .collect()
    }

    /// App protocol 投影。当前内置/ MCP operation 默认对模型可见；
    /// 运行时协议操作没有 App id，不会出现在这里。
    pub fn app_manifests(&self) -> Vec<AppManifest> {
        self.app_ids()
            .into_iter()
            .filter_map(|app_id| self.app_manifest(&app_id))
            .collect()
    }

    pub fn app_manifest(&self, app_id: &ToolAppId) -> Option<AppManifest> {
        let specs = self.app_specs(app_id);
        if specs.is_empty() {
            return None;
        }
        Some(AppManifest {
            protocol_version: 1,
            id: AppId::from_key(app_id.as_str()),
            version: "builtin".to_string(),
            title: title_from_local_name(app_id.local_name()),
            overview: format!("{} installed operations", specs.len()),
            operations: specs
                .into_iter()
                .map(|spec| AppOperationSpec {
                    name: spec.name,
                    overview: spec.overview,
                    description: spec.description,
                    input_schema: spec.input_schema,
                    usage: spec.usage,
                    visibility: AppOperationVisibility::Model,
                    concurrency: AppConcurrency::Exclusive,
                })
                .collect(),
        })
    }

    /// 查询单个 App 的状态与 operation 目录。
    pub fn app_view(&self, app_id: &ToolAppId) -> Option<ToolAppView> {
        let specs = self.app_specs(app_id);
        if specs.is_empty() {
            return None;
        }
        let local = app_id.local_name();
        let mut operations = specs
            .iter()
            .map(|spec| {
                let unavailable_reason =
                    (local == "web" && spec.name == "web_search" && self.get(&spec.name).is_none())
                        .then(|| "web_search requires Tavily configuration".to_string());
                ToolOperationView {
                    name: spec.name.clone(),
                    overview: spec.overview.clone(),
                    available: unavailable_reason.is_none(),
                    unavailable_reason,
                }
            })
            .collect::<Vec<_>>();
        if local == "web" && self.get("web_search").is_none() {
            operations.push(ToolOperationView {
                name: "web_search".into(),
                overview: "Search the web".into(),
                available: false,
                unavailable_reason: Some("web_search requires Tavily configuration".into()),
            });
        }
        let needs_config = operations.iter().any(|operation| !operation.available);
        let detail = if local == "web" {
            operations
                .iter()
                .find(|operation| !operation.available)
                .and_then(|operation| operation.unavailable_reason.clone())
        } else {
            None
        };
        Some(ToolAppView {
            id: app_id.clone(),
            title: title_from_local_name(local),
            overview: format!("{} installed operations", operations.len()),
            status: if needs_config {
                ToolAppStatus::NeedsConfig
            } else {
                ToolAppStatus::Ready
            },
            detail,
            operations,
        })
    }

    /// 一个应用提供的 operation 名称（有序）。
    pub fn app_operations(&self, app_id: &ToolAppId) -> Vec<String> {
        let mut names: Vec<String> = self
            .state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .tools
            .values()
            .filter(|entry| entry.app_id.as_ref() == Some(app_id))
            .map(|entry| entry.spec.name.clone())
            .collect();
        names.sort();
        names
    }

    /// 一个应用的全部 operation 规格，按名称排序，供目录和渐进披露使用。
    pub fn app_specs(&self, app_id: &ToolAppId) -> Vec<ToolSpec> {
        let mut specs: Vec<ToolSpec> = self
            .state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .tools
            .values()
            .filter(|entry| entry.app_id.as_ref() == Some(app_id))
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
        state.origins.remove(&origin.key()).is_some() || before != state.tools.len()
    }

    fn changed(&self) {
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let _ = self.changes.send(generation);
    }
}

impl super::context::AppViewSource for AppRegistry {
    fn app_views(&self) -> Vec<ToolAppView> {
        AppRegistry::app_views(self)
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
