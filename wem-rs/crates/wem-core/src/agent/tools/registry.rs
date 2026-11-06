//! ToolRegistry — 工具注册表
//!
//! 「必须提供哪些能力」做进注册入口的泛型约束：
//! - register       一般工具
//! - register_fs    文件工具（必须实现 FsTool，交出路径）
//! - register_shell 命令工具（必须实现 ShellTool，交出命令）
//!
//! 持有进程当前安装的全部工具，并提供按名称读取。
//! 持 ExecManager + FileReadTracker，供 AgentLoop 注入 ToolContext。

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use super::{FsTool, ShellTool, Tool};
use crate::agent::exec::ExecManager;
use crate::agent::permission::ToolVerdict;
use crate::agent::provider::ToolDef;
use crate::agent::tools::file_tracker::FileReadTracker;

/// 工具执行形态。普通工具没有路径/命令事实；文件和命令工具在注册入口
/// 由类型约束强制交出对应事实面。
#[derive(Clone)]
pub enum ToolHandler {
    Plain(Arc<dyn Tool>),
    Fs {
        tool: Arc<dyn Tool>,
        facts: Arc<dyn FsTool>,
    },
    Shell {
        tool: Arc<dyn Tool>,
        facts: Arc<dyn ShellTool>,
    },
}

impl ToolHandler {
    fn tool(&self) -> &Arc<dyn Tool> {
        match self {
            Self::Plain(tool) => tool,
            Self::Fs { tool, .. } | Self::Shell { tool, .. } => tool,
        }
    }
}

/// 工具来源。内置来源没有外部风险提示；Provider 来源可以携带 MCP、
/// 插件给出的风险提示，提示只作为检查引擎输入。
#[derive(Clone)]
pub enum ToolSource {
    BuiltIn,
    Provider {
        origin: ToolOrigin,
        provider_verdict: Option<ToolVerdict>,
    },
}

impl ToolSource {
    fn origin(&self) -> &ToolOrigin {
        match self {
            Self::BuiltIn => &ToolOrigin::BuiltIn,
            Self::Provider { origin, .. } => origin,
        }
    }

    fn provider_verdict(&self) -> Option<&ToolVerdict> {
        match self {
            Self::BuiltIn => None,
            Self::Provider {
                provider_verdict, ..
            } => provider_verdict.as_ref(),
        }
    }
}

/// 一个工具的注册条目：执行形态、来源和模型可见定义。
#[derive(Clone)]
pub struct ToolEntry {
    pub handler: ToolHandler,
    pub source: ToolSource,
    /// 注册时生成一次；工具不可变，schemars 反射不该每步组装都跑
    pub def: ToolDef,
}

impl ToolEntry {
    pub fn tool(&self) -> &Arc<dyn Tool> {
        match &self.handler {
            ToolHandler::Plain(tool) => tool,
            ToolHandler::Fs { tool, .. } | ToolHandler::Shell { tool, .. } => tool,
        }
    }

    pub fn path_targets(
        &self,
        args: &serde_json::Value,
        working_dir: &std::path::Path,
    ) -> Vec<std::path::PathBuf> {
        match &self.handler {
            ToolHandler::Fs { facts, .. } => facts.path_targets(args, working_dir),
            ToolHandler::Plain(_) | ToolHandler::Shell { .. } => Vec::new(),
        }
    }

    pub fn command_target(&self, args: &serde_json::Value) -> Option<String> {
        match &self.handler {
            ToolHandler::Shell { facts, .. } => facts.command_target(args),
            ToolHandler::Plain(_) | ToolHandler::Fs { .. } => None,
        }
    }

    pub fn provider_verdict(&self) -> Option<&ToolVerdict> {
        self.source.provider_verdict()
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
        let mut registry = ToolRegistry::new();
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
        assert!(matches!(
            registry.get("mcp__github__create_issue").unwrap().source,
            ToolSource::Provider { .. }
        ));
    }

    #[test]
    fn replacing_mcp_origin_removes_old_tools_atomically() {
        let mut registry = ToolRegistry::new();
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
        let mut registry = ToolRegistry::new();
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
    fn handler_shape_follows_registration_entry() {
        let registry = ToolRegistry::new();

        let plain = registry.get("current_time").unwrap();
        assert!(matches!(plain.handler, ToolHandler::Plain(_)));
        assert!(matches!(plain.source, ToolSource::BuiltIn));
        assert!(
            plain
                .path_targets(&serde_json::json!({}), std::path::Path::new("."))
                .is_empty()
        );
        assert!(plain.command_target(&serde_json::json!({})).is_none());

        let fs = registry.get("file_write").unwrap();
        assert!(matches!(fs.handler, ToolHandler::Fs { .. }));
        assert!(fs.command_target(&serde_json::json!({})).is_none());

        let shell = registry.get("shell_exec").unwrap();
        assert!(matches!(shell.handler, ToolHandler::Shell { .. }));
        assert!(
            shell
                .path_targets(&serde_json::json!({}), std::path::Path::new("."))
                .is_empty()
        );
    }
}

/// 工具来源。来源是工具面的生命周期单位：重建、卸载和权限展示都按它操作。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum ToolOrigin {
    BuiltIn,
    Mcp { server: String },
    Plugin { id: String },
}

impl ToolOrigin {
    fn key(&self) -> String {
        match self {
            Self::BuiltIn => "builtin".to_string(),
            Self::Mcp { server } => format!("mcp:{server}"),
            Self::Plugin { id } => format!("plugin:{id}"),
        }
    }
}

pub struct ToolRegistry {
    tools: HashMap<String, ToolEntry>,
    origins: BTreeMap<String, ToolOrigin>,
    /// 每次工具集合变化递增。Step 组装时捕获该值，下一步才允许消费新集合。
    generation: u64,
    /// 统一长任务登记（后台命令/持久进程/子 agent；watchers 经此拿完成通知通道）
    pub tasks: Arc<crate::agent::tasks::TaskRegistry>,
    exec: Arc<ExecManager>,
    /// 后台任务管理器（shell_exec run_in_background）
    background: Arc<crate::agent::exec::BackgroundTaskManager>,
    file_tracker: Arc<FileReadTracker>,
    /// web_search 配置（daemon 注入；None = 不注册 web_search，web_fetch 不受影响）
    web_search_config: Option<wem_protocol::config::WebSearchConfig>,
    /// 知识库存储（knowledge_ops 工具用；None = 未注入）
    store: Option<Arc<crate::knowledge::storage::SqliteStore>>,
}

impl Default for ToolRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolRegistry {
    pub fn new() -> Self {
        let tasks = Arc::new(crate::agent::tasks::TaskRegistry::new());
        let mut reg = Self {
            tools: HashMap::new(),
            origins: BTreeMap::from([("builtin".to_string(), ToolOrigin::BuiltIn)]),
            generation: 0,
            tasks: tasks.clone(),
            exec: Arc::new(ExecManager::new(tasks.clone())),
            background: Arc::new(crate::agent::exec::BackgroundTaskManager::new(tasks)),
            file_tracker: Arc::new(FileReadTracker::new()),
            web_search_config: None,
            store: None,
        };
        reg.register_filesystem_tools();
        reg.register_search_tools();
        reg.register_shell_tools();
        reg.register_knowledge_tools();
        reg.register(Arc::new(super::current_time::CurrentTime));
        reg.register(Arc::new(super::ask_ops::AskUser));
        super::task_ops::register_all(&mut reg);
        // web_fetch 恒注册；web_search 的注册在 set_web_search_config（daemon 注入配置时）
        super::web_ops::register_web_fetch(&mut reg);
        reg
    }

    pub fn set_web_search_config(&mut self, cfg: wem_protocol::config::WebSearchConfig) {
        if let Some(tool) = super::web_ops::WebSearch::from_search_config(&cfg) {
            self.register(Arc::new(tool));
        }
        self.web_search_config = Some(cfg);
    }

    pub fn set_store(&mut self, store: Arc<crate::knowledge::storage::SqliteStore>) {
        self.store = Some(store);
    }

    /// 后台任务持久登记注入（构造期调用：Arc::get_mut 要求 background 计数为 1）
    pub fn set_background_db(&mut self, db: crate::repo::Db) {
        match Arc::get_mut(&mut self.background) {
            Some(mgr) => mgr.set_db(db),
            None => tracing::warn!("background manager 已共享，跳过登记注入"),
        }
    }

    pub fn store(&self) -> Option<Arc<crate::knowledge::storage::SqliteStore>> {
        self.store.clone()
    }

    pub fn exec_manager(&self) -> Arc<ExecManager> {
        self.exec.clone()
    }
    pub fn background_manager(&self) -> Arc<crate::agent::exec::BackgroundTaskManager> {
        self.background.clone()
    }

    /// 统一长任务登记表
    pub fn task_registry(&self) -> Arc<crate::agent::tasks::TaskRegistry> {
        self.tasks.clone()
    }
    pub fn file_tracker(&self) -> Arc<FileReadTracker> {
        self.file_tracker.clone()
    }

    fn register_filesystem_tools(&mut self) {
        self.register_fs(super::file_ops::FileRead);
        self.register_fs(super::file_ops::FileWrite);
        self.register_fs(super::apply_patch::ApplyPatch);
    }

    fn register_search_tools(&mut self) {
        // glob/grep 不走 register_fs：搜索根目录不是「要碰的目标文件」，
        // 危险路径检查管写目标；敏感目录的搜索靠 gitignore 感知遍历拦
        self.register(Arc::new(super::search_ops::Glob));
        self.register(Arc::new(super::search_ops::Grep));
    }

    fn register_shell_tools(&mut self) {
        self.register_shell(super::shell_ops::ShellExec);
    }

    fn register_knowledge_tools(&mut self) {
        self.register(Arc::new(super::knowledge_ops::DocumentList));
        self.register(Arc::new(super::knowledge_ops::DocumentRead));
        self.register(Arc::new(super::knowledge_ops::DocumentAppendBlock));
        self.register(Arc::new(super::knowledge_ops::DocumentUpdateBlock));
        self.register(Arc::new(super::knowledge_ops::DocumentDeleteBlock));
    }

    // ─── 三个注册入口：能力面的存在性由签名保证 ─────────────────

    /// 一般工具：无文件/命令能力面
    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        self.insert(ToolHandler::Plain(tool), ToolSource::BuiltIn);
    }

    /// 文件系工具：必须实现 FsTool（交出要碰的路径，危险路径检查靠它）
    pub fn register_fs<T: FsTool + 'static>(&mut self, tool: T) {
        let a = Arc::new(tool);
        let entry = a.clone() as Arc<dyn Tool>;
        self.insert(
            ToolHandler::Fs {
                tool: entry,
                facts: a,
            },
            ToolSource::BuiltIn,
        );
    }

    /// shell 工具：必须实现 ShellTool（交出命令——危险判定由执行链
    /// 从命令查识别器，不需要工具自带方法）
    pub fn register_shell<T: ShellTool + 'static>(&mut self, tool: T) {
        let a = Arc::new(tool);
        let base: Arc<dyn Tool> = a.clone();
        let cmd: Arc<dyn ShellTool> = a;
        self.insert(
            ToolHandler::Shell {
                tool: base,
                facts: cmd,
            },
            ToolSource::BuiltIn,
        );
    }

    /// 注册 MCP 工具。同名 server 的旧集合会先移除，形成一次原子替换。
    pub fn replace_mcp_tools(
        &mut self,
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
        self.remove_origin(&origin);
        self.origins.insert(origin.key(), origin.clone());
        for (tool, provider_verdict) in tools.into_iter().zip(verdicts) {
            self.insert(
                ToolHandler::Plain(tool),
                ToolSource::Provider {
                    origin: origin.clone(),
                    provider_verdict,
                },
            );
        }
        self.changed();
        Ok(())
    }

    fn insert(&mut self, handler: ToolHandler, source: ToolSource) {
        let name = handler.tool().name().to_string();
        let def = Self::def_of(handler.tool().as_ref());
        let origin = source.origin().clone();
        self.origins.insert(origin.key(), origin);
        self.tools.insert(
            name,
            ToolEntry {
                handler,
                source,
                def,
            },
        );
        self.changed();
    }

    /// 工具的模型可见定义（注册时生成一次，缓存在 ToolEntry.def）
    fn def_of(tool: &dyn Tool) -> ToolDef {
        ToolDef {
            name: tool.name().to_string(),
            description: tool.description().to_string(),
            input_schema: tool.input_schema(),
        }
    }

    pub fn get(&self, name: &str) -> Option<ToolEntry> {
        self.tools.get(name).cloned()
    }

    pub fn all_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.tools.keys().cloned().collect();
        names.sort_unstable();
        names
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn origins(&self) -> Vec<ToolOrigin> {
        self.origins.values().cloned().collect()
    }

    pub fn origin(&self, tool_name: &str) -> Option<ToolOrigin> {
        self.tools
            .get(tool_name)
            .map(|entry| entry.source.origin().clone())
    }

    /// 移除一个来源的全部工具。来源本身也移除；空来源不再出现在工具面。
    pub fn remove_origin(&mut self, origin: &ToolOrigin) {
        let key = origin.key();
        let before = self.tools.len();
        self.tools
            .retain(|_, entry| entry.source.origin() != origin);
        let removed = before != self.tools.len();
        if self.origins.remove(&key).is_some() || removed {
            self.changed();
        }
    }

    fn changed(&mut self) {
        self.generation = self.generation.saturating_add(1);
    }
}
