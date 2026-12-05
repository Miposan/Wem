//! daemon 进程的初始化序列：config → db → provider → tools → hub → daemon_state
//!
//! 服务端启动时构建全部 agent 组件。客户端（TUI / 桌面端）不经过这里。

use std::sync::Arc;

use wem_agent::agent::hook::HookEngine;
use wem_agent::agent::tools::{McpRegistry, ToolRegistry};
use wem_agent::agent::{SessionRegistry, SessionRegistryConfig};
use wem_agent::repo::Db;
use wem_agent_core::model::ModelRegistry;
use wem_protocol::settings::Config;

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
    let cfg = crate::config::file::load();
    // 生产目录骨架（会话/日志/本地模型）一次建好：用户看得见东西都在哪
    wem_layout::ensure_layout();
    let db = wem_agent::repo::init_db(&cfg.database.path).unwrap_or_else(|e| {
        tracing::error!("数据库初始化失败: {e}");
        std::process::exit(1);
    });

    let model_registry = build_model_registry(&cfg);
    let tools = build_tools(&cfg);
    // 启动即校验档：坏档不允许带着跑起来（写盘与热重载走 commit::apply 的同一份校验）
    if let Err(error) = crate::config::validate::validate_profiles(&cfg.agent.profile, &tools) {
        tracing::error!("配置 profile 段不合法：{error}");
        std::process::exit(1);
    }
    recover_interrupted_tasks(&db);
    let hub = build_runtime(&cfg, db.clone(), model_registry.clone(), tools);
    // 启动与配置热重载走同一个对齐入口：连不上的 server 记 warn 跳过
    let mcp = Arc::new(McpRegistry::new());
    crate::mcp_align::align_once(
        &mcp,
        &crate::config::kernel::mcp_servers(&cfg.agent.mcp_servers),
        &hub.tool_registry(),
    )
    .await;
    mcp.clone().spawn_refresh(hub.tool_registry());
    // 热重载引起的对齐交给后台的一条循环：保存配置的人不等连接
    let mcp_align = crate::mcp_align::McpAligner::spawn(mcp, hub.tool_registry());
    // 闲置回收循环（子 agent 空闲休眠 + 会话闲置卸载）
    wem_agent::agent::sessions::watchers::MaintenanceScheduler::new(hub.clone()).spawn();
    let daemon_state = build_daemon_state(hub, &cfg, mcp_align);

    let asset_data_root = derive_asset_root(&cfg.database.path);
    let knowledge = open_knowledge(&asset_data_root);

    DaemonContext {
        daemon_state,
        knowledge,
        asset_data_root,
    }
}

/// 打开知识库：照着数据目录里的清单，把打开过的工作空间再打开一遍。
fn open_knowledge(data_root: &str) -> Arc<Knowledge> {
    let registry = std::path::Path::new(data_root).join("workspaces.json");
    Knowledge::load(&registry)
}

fn build_model_registry(cfg: &Config) -> ModelRegistry {
    let settings = crate::config::kernel::agent_settings(&cfg.agent);
    match wem_agent::agent::endpoints::build_registry(
        &settings,
        &wem_agent::agent::sessions::prompt_text::DefaultPrompt,
    ) {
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
    wem_agent::agent::process::set_shell_override(cfg.agent.shell.clone());
    ToolRegistry::new()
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
) -> Arc<SessionRegistry> {
    let settings = crate::config::kernel::agent_settings(&cfg.agent);
    let hooks = HookEngine::new(settings.hooks.clone());
    Arc::new(SessionRegistry::with_db(
        db,
        SessionRegistryConfig::from(&settings),
        model_registry,
        tools,
        hooks,
    ))
}

fn build_daemon_state(
    session_manager: Arc<SessionRegistry>,
    cfg: &Config,
    mcp_align: crate::mcp_align::McpAligner,
) -> Arc<DaemonState> {
    Arc::new(DaemonState {
        session_manager,
        mcp_align,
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
