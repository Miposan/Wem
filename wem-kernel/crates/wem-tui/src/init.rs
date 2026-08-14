//! 初始化序列：config → db → provider → tools → runtime → agent_state
//!
//! 供 main.rs 的 Serve / Chat 路径共用。

use std::sync::Arc;

use wem_core::agent::hooks::HookEngine;
use wem_core::agent::model_registry::ModelRegistry;
use wem_core::agent::runtime::AgentRuntimeHub;
use wem_core::agent::session::SessionManager;
use wem_core::agent::tools::ToolRegistry;
use wem_core::config::Config;
use wem_core::knowledge::storage::SqliteStore;
use wem_core::repo::Db;

/// 初始化的全部产物，供 Serve / Chat 使用
pub struct AppContext {
    pub config: &'static Config,
    pub agent_state: Arc<wem_daemon::AgentState>,
    pub store: Arc<SqliteStore>,
    pub asset_data_root: String,
    pub default_model: String,
}

/// 从配置文件初始化全部组件。
/// 失败时打印错误并 exit(1)。
pub async fn init() -> AppContext {
    let cfg = wem_core::config::load();
    let db = wem_core::repo::init_db(&cfg.database.path).unwrap_or_else(|e| {
        eprintln!("数据库初始化失败: {e}");
        std::process::exit(1);
    });

    let model_registry = build_model_registry(&cfg);
    let store = Arc::new(SqliteStore::new(db.clone()));
    let tools = build_tools(&cfg, store.clone()).await;
    let runtime = build_runtime(&cfg, db, model_registry.clone(), tools);
    let agent_state = build_agent_state(&cfg, runtime, &model_registry);
    let asset_data_root = derive_asset_root(&cfg.database.path);
    let default_model = model_registry.default_model().to_string();

    AppContext {
        config: cfg,
        agent_state,
        store,
        asset_data_root,
        default_model,
    }
}

fn build_model_registry(cfg: &Config) -> ModelRegistry {
    match wem_core::agent::provider::build_from_config(&cfg.agent) {
        Ok(providers) => ModelRegistry::from_providers(providers, cfg.agent.default_model.clone()),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}

async fn build_tools(cfg: &Config, store: Arc<SqliteStore>) -> Arc<ToolRegistry> {
    let mut registry = ToolRegistry::new();
    registry.set_store(store);
    if !cfg.agent.mcp_servers.is_empty() {
        match wem_core::agent::mcp::McpManager::connect_all(&cfg.agent.mcp_servers).await {
            Ok((_manager, mcp_tools)) => {
                for tool in mcp_tools {
                    registry.register(tool);
                }
            }
            Err(e) => eprintln!("MCP connection failed: {}", e),
        }
    }
    Arc::new(registry)
}

fn build_runtime(
    cfg: &Config,
    db: Db,
    model_registry: ModelRegistry,
    tools: Arc<ToolRegistry>,
) -> Arc<AgentRuntimeHub> {
    let hooks = HookEngine::new(cfg.agent.hooks.clone());
    Arc::new(AgentRuntimeHub::new(
        Arc::new(SessionManager::with_db(db.clone())),
        model_registry,
        tools,
        200_000,
        Some(db),
        hooks,
    ))
}

fn build_agent_state(
    cfg: &Config,
    runtime: Arc<AgentRuntimeHub>,
    model_registry: &ModelRegistry,
) -> Arc<wem_daemon::AgentState> {
    Arc::new(wem_daemon::AgentState {
        runtime,
        config_info: wem_daemon::AgentConfigInfo {
            provider: model_registry.default().info.id.clone(),
            model: model_registry.default_model().to_string(),
            max_tokens: cfg.agent.max_tokens,
            max_context_tokens: 200_000,
        },
    })
}

fn derive_asset_root(db_path: &str) -> String {
    std::path::Path::new(db_path)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| ".".to_string())
}
