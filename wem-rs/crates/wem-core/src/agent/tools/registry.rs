//! ToolRegistry — 工具注册表
//!
//! 「必须提供哪些能力」做进注册入口的泛型约束（02 阶段一）：
//! - register       一般工具
//! - register_fs    文件系工具（必须实现 FsTool，交出路径）
//! - register_shell shell 工具（必须实现 ShellTool，交出命令 + 自带判定）
//!
//! 按名称查找工具；按 allowed_tools 过滤生成 ToolDef / prompt。
//! 持 ExecManager + FileReadTracker，供 AgentLoop 注入 ToolContext。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use super::{FsTool, ShellTool, Tool, ToolVerdict};
use crate::agent::exec::ExecManager;
use crate::agent::provider::ToolDef;
use crate::agent::tools::file_tracker::FileReadTracker;

/// 一个工具的注册条目：本体 + 可选的能力面（同一份 Arc 的几个视角）。
/// 执行链按有没有这个面分派；能力面的存在性由注册入口的泛型约束保证。
#[derive(Clone)]
pub struct ToolEntry {
    pub tool: Arc<dyn Tool>,
    /// 来源：内置工具、某个 MCP server，或未来的插件包
    pub origin: ToolOrigin,
    pub fs: Option<Arc<dyn FsTool>>,
    pub shell: Option<Arc<dyn ShellTool>>,
    /// 静态判定（MCP 的 destructiveHint）：注册时登记，判定阶段直接读
    pub static_verdict: Option<ToolVerdict>,
    /// 模型可见定义（name/description/schema），注册时生成一次——
    /// 工具不可变，schemars 反射不该每步组装都跑一遍
    pub def: ToolDef,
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
        registry.replace_mcp_tools(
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
    }

    #[test]
    fn replacing_mcp_origin_removes_old_tools_atomically() {
        let mut registry = ToolRegistry::new();
        registry.replace_mcp_tools(
            "github",
            vec![Arc::new(DummyTool("mcp__github__old"))],
            vec![None],
        )
        .unwrap();
        registry.replace_mcp_tools(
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
        self.insert(tool, None, None, None, ToolOrigin::BuiltIn);
    }

    /// 文件系工具：必须实现 FsTool（交出要碰的路径，危险路径检查靠它）
    pub fn register_fs<T: FsTool + 'static>(&mut self, tool: T) {
        let a = Arc::new(tool);
        let def = Self::def_of(a.as_ref());
        let name = def.name.clone();
        let entry = a.clone() as Arc<dyn Tool>;
        self.tools.insert(
            name,
            ToolEntry {
                tool: entry,
                origin: ToolOrigin::BuiltIn,
                fs: Some(a),
                shell: None,
                static_verdict: None,
                def,
            },
        );
        self.changed();
    }

    /// shell 工具：必须实现 ShellTool（交出命令——危险判定由执行链
    /// 从命令查识别器，不需要工具自带方法）
    pub fn register_shell<T: ShellTool + 'static>(&mut self, tool: T) {
        let a = Arc::new(tool);
        let def = Self::def_of(a.as_ref());
        let name = def.name.clone();
        let base: Arc<dyn Tool> = a.clone();
        let cmd: Arc<dyn ShellTool> = a;
        self.tools.insert(
            name,
            ToolEntry {
                tool: base,
                origin: ToolOrigin::BuiltIn,
                fs: None,
                shell: Some(cmd),
                static_verdict: None,
                def,
            },
        );
        self.changed();
    }

    /// 带静态判定的内置工具注册
    pub fn register_with_verdict(&mut self, tool: Arc<dyn Tool>, verdict: Option<ToolVerdict>) {
        self.insert(tool, None, None, verdict, ToolOrigin::BuiltIn);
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
        for (tool, verdict) in tools.into_iter().zip(verdicts) {
            self.insert(tool, None, None, verdict, origin.clone());
        }
        self.changed();
        Ok(())
    }

    fn insert(
        &mut self,
        tool: Arc<dyn Tool>,
        fs: Option<Arc<dyn FsTool>>,
        shell: Option<Arc<dyn ShellTool>>,
        static_verdict: Option<ToolVerdict>,
        origin: ToolOrigin,
    ) {
        let name = tool.name().to_string();
        let def = Self::def_of(tool.as_ref());
        self.origins.insert(origin.key(), origin.clone());
        self.tools.insert(
            name,
            ToolEntry {
                tool,
                origin,
                fs,
                shell,
                static_verdict,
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

    pub fn tool_defs(&self, allowed: &[String]) -> Vec<ToolDef> {
        self.filtered(allowed)
            .into_iter()
            .map(|(_, e)| e.def.clone())
            .collect()
    }

    pub fn tool_prompts(&self, allowed: &[String]) -> Vec<(&str, &str)> {
        self.filtered(allowed)
            .into_iter()
            .map(|(_, e)| (e.tool.name(), e.tool.prompt()))
            .collect()
    }

    fn filtered(&self, allowed: &[String]) -> Vec<(&String, &ToolEntry)> {
        let allowed_set: HashSet<&str> = allowed.iter().map(String::as_str).collect();
        let mut entries: Vec<_> = self
            .tools
            .iter()
            .filter(|(name, _)| allowed_set.is_empty() || allowed_set.contains(name.as_str()))
            .collect();
        entries.sort_unstable_by_key(|(name_a, _)| *name_a);
        entries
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
        self.tools.get(tool_name).map(|entry| entry.origin.clone())
    }

    /// 移除一个来源的全部工具。来源本身也移除；空来源不再出现在工具面。
    pub fn remove_origin(&mut self, origin: &ToolOrigin) {
        let key = origin.key();
        let before = self.tools.len();
        self.tools.retain(|_, entry| entry.origin != *origin);
        let removed = before != self.tools.len();
        if self.origins.remove(&key).is_some() || removed {
            self.changed();
        }
    }

    fn changed(&mut self) {
        self.generation = self.generation.saturating_add(1);
    }
}
