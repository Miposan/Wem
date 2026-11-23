//! daemon 进程的初始化序列：config → db → provider → tools → hub → daemon_state
//!
//! 服务端启动时构建全部 agent 组件。客户端（TUI / 桌面端）不经过这里。

use std::sync::Arc;

use wem_core::agent::hooks::HookEngine;
use wem_core::agent::provider::ModelRegistry;
use wem_core::agent::tools::{ToolProvider, ToolRegistry};
use wem_core::agent::{SessionManager, SessionManagerConfig};
use wem_core::config::Config;
use wem_core::knowledge::storage::SqliteStore;
use wem_core::repo::Db;

use crate::DaemonState;

/// 初始化的全部产物，供 daemon 启动使用
pub(crate) struct DaemonContext {
    pub daemon_state: Arc<DaemonState>,
    pub store: Arc<SqliteStore>,
    pub asset_data_root: String,
}

/// 从配置文件初始化全部组件。失败时打印错误并 exit(1)。
pub(crate) async fn init() -> DaemonContext {
    let cfg = crate::config_file::load();
    // 生产目录骨架（会话/日志/本地模型）一次建好：用户看得见东西都在哪
    wem_protocol::paths::ensure_layout();
    let db = wem_core::repo::init_db(&cfg.database.path).unwrap_or_else(|e| {
        tracing::error!("数据库初始化失败: {e}");
        std::process::exit(1);
    });

    let model_registry = build_model_registry(&cfg);
    let store = Arc::new(SqliteStore::new(db.clone()));
    let (tools, mcp_manager) = build_tools(&cfg).await;
    recover_interrupted_tasks(&db);
    let hub = build_runtime(&cfg, db, model_registry.clone(), tools);
    if let Some(manager) = mcp_manager {
        manager.spawn_refresh(hub.tool_registry());
    }
    // 子 agent 空闲扫描循环（Idle 超时 → checkpoint 休眠换出）
    wem_core::agent::sessions::watchers::MaintenanceScheduler::new(
        hub.sessions_map(),
        hub.sub_agent_idle_timeout(),
    )
    .spawn();
    let daemon_state = build_daemon_state(hub, &cfg);

    let asset_data_root = derive_asset_root(&cfg.database.path);

    DaemonContext {
        daemon_state,
        store,
        asset_data_root,
    }
}

fn build_model_registry(cfg: &Config) -> ModelRegistry {
    match wem_core::agent::endpoints::build_registry(&cfg.agent) {
        Ok(registry) => registry,
        Err(e) => {
            // 未配置供应商不致命：内核照常服务——设置界面的 RPC 才有得谈，
            // 用户是在界面里配供应商的；真用模型时再给「未配置供应商」的
            // 明确错误。配好后配置热重载，注册表随之生效
            tracing::warn!("{e}；以内核空注册表启动，配置供应商后自动生效");
            ModelRegistry::empty()
        }
    }
}

async fn build_tools(
    cfg: &Config,
) -> (
    ToolRegistry,
    Option<Arc<wem_core::agent::tools::mcp::McpManager>>,
) {
    // shell 覆盖注入（wem.json [agent].shell；core 不读配置——装配方喂）
    wem_core::agent::shell::set_shell_override(cfg.agent.shell.clone());
    let registry = ToolRegistry::new();
    if let Some(ws) = &cfg.agent.web_search {
        registry.set_web_search_config(ws.clone());
    }
    if cfg.agent.mcp_servers.is_empty() {
        return (registry, None);
    }

    // connect_all 自带容错：单个 server 失败只跳过该 server（warn 日志）
    let (manager, providers) =
        wem_core::agent::tools::mcp::McpManager::connect_all(&cfg.agent.mcp_servers).await;
    for provider in providers {
        if let Err(e) = provider.install(&registry) {
            tracing::warn!("MCP provider '{}' installation failed: {e}", provider.name);
        }
    }
    (registry, Some(Arc::new(manager)))
}

fn recover_interrupted_tasks(db: &wem_core::repo::Db) {
    // daemon 重启后，旧进程已经不存在，遗留 running 行统一标成 interrupted。
    let recovered = wem_core::repo::background_repo::recover_interrupted(db)
        + wem_core::repo::agent_repo::recover_interrupted(db);
    if recovered > 0 {
        tracing::info!("后台任务恢复：{recovered} 个进行中任务标记为 interrupted");
    }
}

fn build_runtime(
    cfg: &Config,
    db: Db,
    model_registry: ModelRegistry,
    tools: ToolRegistry,
) -> Arc<SessionManager> {
    let hooks = HookEngine::new(cfg.agent.hooks.clone());
    Arc::new(SessionManager::with_db(
        db,
        SessionManagerConfig::from(&cfg.agent),
        model_registry,
        tools,
        hooks,
    ))
}

fn build_daemon_state(session_manager: Arc<SessionManager>, cfg: &Config) -> Arc<DaemonState> {
    Arc::new(DaemonState {
        session_manager,
        audio: std::sync::Arc::new(std::sync::RwLock::new(cfg.audio.clone())),
        agent_defaults: std::sync::Arc::new(std::sync::RwLock::new(crate::state::AgentDefaults {
            fallback_model: cfg.agent.fallback_model.clone(),
            budget_tokens: cfg.agent.budget_tokens,
        })),
    })
}

fn derive_asset_root(db_path: &str) -> String {
    std::path::Path::new(db_path)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| ".".to_string())
}
