//! daemon 进程的初始化序列：config → db → provider → tools → hub → daemon_state
//!
//! 服务端启动时构建全部 agent 组件。客户端（TUI / 桌面端）不经过这里。

use std::sync::Arc;

use wem_agent::agent::hooks::HookEngine;
use wem_agent::agent::provider::ModelRegistry;
use wem_agent::agent::tools::{McpManager, ToolRegistry};
use wem_agent::agent::{SessionManager, SessionManagerConfig};
use wem_agent::repo::Db;
use wem_protocol::config::Config;

use crate::DaemonState;
use crate::knowledge::Knowledge;

/// 初始化的全部产物，供 daemon 启动使用
pub(crate) struct DaemonContext {
    pub daemon_state: Arc<DaemonState>,
    pub knowledge: Arc<Knowledge>,
    pub asset_data_root: String,
}

/// 从配置文件初始化全部组件。失败时打印错误并 exit(1)。
pub(crate) async fn init() -> DaemonContext {
    let cfg = crate::config_file::load();
    // 生产目录骨架（会话/日志/本地模型）一次建好：用户看得见东西都在哪
    wem_protocol::paths::ensure_layout();
    let db = wem_agent::repo::init_db(&cfg.database.path).unwrap_or_else(|e| {
        tracing::error!("数据库初始化失败: {e}");
        std::process::exit(1);
    });

    let model_registry = build_model_registry(&cfg);
    let tools = build_tools(&cfg);
    recover_interrupted_tasks(&db);
    let hub = build_runtime(&cfg, db.clone(), model_registry.clone(), tools);
    // 启动与配置热重载走同一个对齐入口：连不上的 server 记 warn 跳过
    let mcp = Arc::new(McpManager::new());
    crate::config_file::sync_mcp(&mcp, &cfg, &hub.tool_registry()).await;
    mcp.clone().spawn_refresh(hub.tool_registry());
    // 子 agent 空闲扫描循环（Idle 超时 → checkpoint 休眠换出）
    wem_agent::agent::sessions::watchers::MaintenanceScheduler::new(
        hub.sessions_map(),
        hub.sub_agent_idle_timeout(),
    )
    .spawn();
    let daemon_state = build_daemon_state(hub, &cfg, mcp);

    let asset_data_root = derive_asset_root(&cfg.database.path);
    let knowledge = open_knowledge(&db, &asset_data_root);

    DaemonContext {
        daemon_state,
        knowledge,
        asset_data_root,
    }
}

/// 打开知识库：照着数据目录里的清单，把打开过的工作空间再打开一遍。
///
/// 旧库还在的话，每次启动都试着把里面的文档导出成包，放进数据目录下的 notes。每一篇都
/// 导出成功才删旧表；有一篇导不出来，旧表原样留着，那是它唯一的一份。
///
/// 清单还没有的那一次启动，是从上一版升上来的。数据目录下已经有 notes 的，把它打开成
/// 一个工作空间，里面的文档一篇不丢。
fn open_knowledge(db: &Db, data_root: &str) -> Arc<Knowledge> {
    let data = std::path::Path::new(data_root);
    let notes = data.join("notes");
    let registry = data.join("workspaces.json");
    let failed = |what: &str, error: String| -> ! {
        tracing::error!("{what}: {error}");
        std::process::exit(1);
    };
    if wem_knowledge::migrate::has_legacy(db)
        .unwrap_or_else(|error| failed("读旧库失败", error.to_string()))
    {
        if let Err(source) = std::fs::create_dir_all(&notes) {
            failed("建不了 notes 文件夹", source.to_string());
        }
        let import = wem_knowledge::migrate::import_legacy(db, &notes)
            .unwrap_or_else(|error| failed("导出旧库失败", error.to_string()));
        if import.skipped.is_empty() {
            wem_knowledge::migrate::drop_legacy_tables(db)
                .unwrap_or_else(|error| failed("删旧表失败", error.to_string()));
            tracing::info!(
                count = import.documents.len(),
                "旧库里的文档已经导出成文档包，旧表已删除"
            );
        } else {
            for skipped in &import.skipped {
                tracing::warn!(
                    doc_id = %skipped.doc_id,
                    title = %skipped.title,
                    reason = %skipped.reason,
                    "旧库里的这一篇导不出来，旧表原样留着"
                );
            }
        }
    }
    let first_run = !registry.exists();
    let knowledge = Knowledge::load(&registry);
    if first_run && notes.is_dir() {
        knowledge
            .init(&notes)
            .unwrap_or_else(|error| failed("打开 notes 这个工作空间失败", error.to_string()));
    }
    knowledge
}

fn build_model_registry(cfg: &Config) -> ModelRegistry {
    match wem_agent::agent::endpoints::build_registry(&cfg.agent) {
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

fn build_tools(cfg: &Config) -> ToolRegistry {
    // shell 覆盖注入（wem.json [agent].shell；core 不读配置——装配方喂）
    wem_agent::agent::shell::set_shell_override(cfg.agent.shell.clone());
    let registry = ToolRegistry::new();
    if let Some(ws) = &cfg.agent.web_search {
        registry.set_web_search_config(ws.clone());
    }
    registry
}

fn recover_interrupted_tasks(db: &wem_agent::repo::Db) {
    // daemon 重启后，旧进程已经不存在，遗留 running 行统一标成 interrupted。
    let recovered = wem_agent::repo::background_repo::recover_interrupted(db)
        + wem_agent::repo::agent_repo::recover_interrupted(db);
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

fn build_daemon_state(
    session_manager: Arc<SessionManager>,
    cfg: &Config,
    mcp: Arc<McpManager>,
) -> Arc<DaemonState> {
    Arc::new(DaemonState {
        session_manager,
        mcp,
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
