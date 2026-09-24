//! ToolRegistry — 工具注册表
//!
//! 按名称查找工具；按 allowed_tools 过滤生成 ToolDef / prompt。
//! 持 ExecManager + FileReadTracker，供 AgentLoop 注入 ToolContext。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::Tool;
use crate::agent::provider::ToolDef;
use crate::agent::exec::ExecManager;
use crate::agent::tools::file_tracker::FileReadTracker;

pub struct ToolRegistry {
    tools: HashMap<String, Arc<dyn Tool>>,
    exec: Arc<ExecManager>,
    /// 后台任务管理器（shell_exec run_in_background；watchers 经此拿完成通知通道）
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
        let mut reg = Self {
            tools: HashMap::new(),
            exec: Arc::new(ExecManager::new()),
            background: Arc::new(crate::agent::exec::BackgroundTaskManager::new()),
            file_tracker: Arc::new(FileReadTracker::new()),
            web_search_config: None,
            store: None,
        };
        reg.register_filesystem_tools();
        reg.register_search_tools();
        reg.register_shell_tools();
        reg.register_exec_tools();
        super::agent_ops::register_all(&mut reg);
        reg.register_knowledge_tools();
        reg.register(Arc::new(super::current_time::CurrentTime));
        reg.register(Arc::new(crate::agent::exec::BackgroundTaskList));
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

    pub fn exec_manager(&self) -> Arc<ExecManager> { self.exec.clone() }
    pub fn background_manager(&self) -> Arc<crate::agent::exec::BackgroundTaskManager> {
        self.background.clone()
    }
    pub fn file_tracker(&self) -> Arc<FileReadTracker> { self.file_tracker.clone() }

    fn register_filesystem_tools(&mut self) {
        self.register(Arc::new(super::file_ops::FileRead));
        self.register(Arc::new(super::file_ops::FileWrite));
        self.register(Arc::new(super::apply_patch::ApplyPatch));
    }

    fn register_search_tools(&mut self) {
        self.register(Arc::new(super::search_ops::Glob));
        self.register(Arc::new(super::search_ops::Grep));
    }

    fn register_shell_tools(&mut self) {
        self.register(Arc::new(super::shell_ops::ShellExec));
    }

    fn register_exec_tools(&mut self) {
        self.register(Arc::new(super::exec_ops::ExecCommand));
        self.register(Arc::new(super::exec_ops::WriteStdin));
    }

    fn register_knowledge_tools(&mut self) {
        self.register(Arc::new(super::knowledge_ops::DocumentList));
        self.register(Arc::new(super::knowledge_ops::DocumentRead));
        self.register(Arc::new(super::knowledge_ops::DocumentAppendBlock));
        self.register(Arc::new(super::knowledge_ops::DocumentUpdateBlock));
        self.register(Arc::new(super::knowledge_ops::DocumentDeleteBlock));
    }

    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        self.tools.insert(tool.name().to_string(), tool);
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    pub fn tool_defs(&self, allowed: &[String]) -> Vec<ToolDef> {
        self.filtered_tools(allowed)
            .into_iter()
            .map(|(_, tool)| ToolDef {
                name: tool.name().to_string(),
                description: tool.description().to_string(),
                input_schema: tool.input_schema(),
            })
            .collect()
    }

    pub fn tool_prompts(&self, allowed: &[String]) -> Vec<(&str, &str)> {
        self.filtered_tools(allowed)
            .into_iter()
            .map(|(_, tool)| (tool.name(), tool.prompt()))
            .collect()
    }

    fn filtered_tools(&self, allowed: &[String]) -> Vec<(&String, &Arc<dyn Tool>)> {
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
}
