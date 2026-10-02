//! daemon 进程的初始化序列：config → db → provider → tools → hub → daemon_state
//!
//! 服务端启动时构建全部 agent 组件。客户端（TUI / 桌面端）不经过这里。

use std::sync::Arc;

use wem_core::agent::hooks::HookEngine;
use wem_core::agent::provider::ModelRegistry;
use wem_core::agent::SessionManager;
use wem_core::agent::tools::ToolRegistry;
use wem_core::config::Config;
use wem_core::knowledge::storage::SqliteStore;
use wem_core::repo::Db;

use crate::DaemonState;

/// 初始化的全部产物，供 daemon 启动使用
pub struct DaemonContext {
    pub config: Arc<Config>,
    pub daemon_state: Arc<DaemonState>,
    pub store: Arc<SqliteStore>,
    pub asset_data_root: String,
}

/// 从配置文件初始化全部组件。失败时打印错误并 exit(1)。
pub async fn init() -> DaemonContext {
    let cfg = crate::config_file::load();
    warn_legacy_db(&cfg);
    let db = wem_core::repo::init_db(&cfg.database.path).unwrap_or_else(|e| {
        tracing::error!("数据库初始化失败: {e}");
        std::process::exit(1);
    });

    let model_registry = build_model_registry(&cfg);
    let store = Arc::new(SqliteStore::new(db.clone()));
    let tools = build_tools(&cfg, store.clone(), &db).await;
    let hub = build_runtime(&cfg, db, model_registry.clone(), tools);
    // 后台任务完成通知消费循环（广播 SystemNotice + 触发新 loop）
    tokio::spawn(wem_core::agent::sessions::watchers::watch_background_tasks(
        hub.sessions_map(), hub.exec_ctx(),
    ));
    // 子 agent 空闲扫描循环（Idle 超时 → checkpoint 休眠换出）
    tokio::spawn(wem_core::agent::sessions::watchers::watch_sub_agent_idle(
        hub.sessions_map(), hub.exec_ctx(),
    ));
    let daemon_state = build_daemon_state(hub, &cfg);

    // 本地 ASR 模型后台预热（已放置时）：把 recognizer 懒加载的秒级成本
    // 挪到启动期，首次语音输入不再等待；模型未放置时静默跳过
    {
        let audio_cfg = cfg.audio.clone();
        tokio::spawn(async move {
            wem_core::audio::warmup(&audio_cfg).await;
        });
    }
    let asset_data_root = derive_asset_root(&cfg.database.path);

    DaemonContext {
        config: cfg,
        daemon_state,
        store,
        asset_data_root,
    }
}

fn build_model_registry(cfg: &Config) -> ModelRegistry {
    match wem_core::agent::provider::build_from_config(&cfg.agent) {
        Ok(providers) => ModelRegistry::from_providers(providers, cfg.agent.default_model.clone()),
        Err(e) => {
            tracing::error!("{e}");
            std::process::exit(1);
        }
    }
}

/// 旧版数据提示：旧版本的数据库默认建在「启动目录/wem-data/」下面。启动时
/// 如果发现那里有旧库、而新路径（~/.wem/wem.db）还没有库，就在日志里提醒
/// 用户搬移。只提醒，不自动搬——不替用户动文件。
fn warn_legacy_db(cfg: &Config) {
    let legacy = std::path::Path::new("wem-data").join("wem.db");
    let current = std::path::Path::new(&cfg.database.path);
    if legacy.is_file()
        && !current.exists()
        && cfg.database.path == wem_protocol::paths::default_db_path().to_string_lossy() {
        tracing::warn!(
            legacy = %legacy.canonicalize().map(|p| p.display().to_string()).unwrap_or_default(),
            current = %current.display(),
            "检测到旧版 cwd 相对路径的数据库；历史会话在旧库中。\
             需要保留请手动搬移，或设 WEM_DB_PATH 指向旧库（不自动迁移）"
        );
    }
}

async fn build_tools(cfg: &Config, store: Arc<SqliteStore>, db: &wem_core::repo::Db) -> ToolRegistry {
    // shell 覆盖注入（wem.json [agent].shell；core 不读配置——装配方喂）
    wem_core::agent::tools::shell_ops::set_shell_override(cfg.agent.shell.clone());
    let mut registry = ToolRegistry::new();
    registry.set_store(store);
    // 后台 bash 持久登记 + 启动恢复（残留 running → interrupted：进程随旧 daemon 已死）
    registry.set_background_db(db.clone());
    let recovered = wem_core::repo::background_repo::recover_interrupted(db)
        + wem_core::repo::agent_repo::recover_interrupted(db);
    if recovered > 0 {
        tracing::info!("后台任务恢复：{recovered} 个进行中任务标记为 interrupted");
    }
    if let Some(ws) = &cfg.agent.web_search {
        registry.set_web_search_config(ws.clone());
    }
    if !cfg.agent.mcp_servers.is_empty() {
        // connect_all 自带容错：单个 server 失败只跳过该 server（warn 日志）
        let (_manager, mcp_tools) =
            wem_core::agent::tools::mcp::McpManager::connect_all(&cfg.agent.mcp_servers).await;
        for tool in mcp_tools {
            registry.register_with_verdict(tool.clone(), tool.verdict());
        }
    }
    registry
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
        cfg.agent.context_policy.clone(),
        model_registry,
        tools,
        hooks,
        cfg.agent.max_sub_agents,
        cfg.agent.idle_timeout_secs,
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
