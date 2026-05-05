//! Wem Kernel — 启动 HTTP server + CLI TUI

use std::sync::Arc;

use wem_kernel::agent::handler::{AgentConfigInfo, AgentState};
use wem_kernel::agent::mcp::McpManager;
use wem_kernel::agent::model_registry::ModelRegistry;
use wem_kernel::agent::provider::anthropic_compatible::AnthropicProvider;
use wem_kernel::agent::provider::openai_compatible::OpenAICompatibleProvider;
use wem_kernel::agent::provider::Provider;
use wem_kernel::agent::runtime::AgentRuntime;
use wem_kernel::agent::session::SessionManager;
use wem_kernel::agent::tools::ToolRegistry;
use wem_kernel::config;

fn build_provider(
    provider_type: &str,
    api_key: &str,
    base_url: &str,
    model: &str,
    max_tokens: u32,
    custom_headers: &std::collections::HashMap<String, String>,
) -> Arc<dyn Provider> {
    match provider_type {
        "openai_compatible" => {
            let mut p = OpenAICompatibleProvider::with_headers(
                api_key.to_string(),
                base_url.to_string(),
                model.to_string(),
                custom_headers.clone(),
            );
            p = p.with_max_tokens(max_tokens);
            Arc::new(p)
        }
        _ => {
            let mut p = AnthropicProvider::new(api_key.to_string());
            if base_url != "https://api.anthropic.com" {
                p = p.with_base_url(base_url.to_string());
            }
            if model != "claude-sonnet-4-20250514" {
                p = p.with_model(model.to_string());
            }
            Arc::new(p)
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cfg = config::load();
    let addr = format!("{}:{}", cfg.server.host, cfg.server.port);
    let db = wem_kernel::repo::init_db(&cfg.database.path)?;

    // ─── 构建 Agent 核心 ──────────────────────────────────

    let default_provider = build_provider(
        &cfg.agent.provider,
        &cfg.agent.api_key,
        &cfg.agent.base_url,
        &cfg.agent.model,
        cfg.agent.max_tokens,
        &cfg.agent.custom_headers,
    );

    let mut model_registry = ModelRegistry::single(default_provider, cfg.agent.model.clone());

    // Router model (optional)
    if let Some(ref router_cfg) = cfg.agent.router {
        if let Some(ref model) = router_cfg.model {
            let base_url = router_cfg
                .base_url
                .as_deref()
                .unwrap_or(&cfg.agent.base_url);
            let api_key = router_cfg
                .api_key
                .as_deref()
                .unwrap_or(&cfg.agent.api_key);
            let router_provider = build_provider(
                &cfg.agent.provider,
                api_key,
                base_url,
                model,
                cfg.agent.max_tokens,
                &cfg.agent.custom_headers,
            );
            model_registry.set_router(router_provider, model.clone());
        }
    }

    let mut registry = ToolRegistry::new();
    if !cfg.agent.mcp_servers.is_empty() {
        match McpManager::connect_all(&cfg.agent.mcp_servers).await {
            Ok((_manager, mcp_tools)) => {
                for tool in mcp_tools {
                    registry.register(tool);
                }
            }
            Err(e) => eprintln!("MCP connection failed: {}", e),
        }
    }
    let tools = Arc::new(registry);
    let runtime = Arc::new(AgentRuntime::new(
        Arc::new(SessionManager::with_db(db.clone())),
        model_registry,
        tools,
        200_000,
        Some(db.clone()),
    ));

    // ─── 后台启动 HTTP server（端口冲突时仅警告，不阻塞 CLI） ───

    let agent_state = Arc::new(AgentState {
        runtime: runtime.clone(),
        config_info: AgentConfigInfo {
            provider: cfg.agent.provider.clone(),
            model: cfg.agent.model.clone(),
            max_tokens: cfg.agent.max_tokens,
            max_context_tokens: 200_000,
        },
    });
    let asset_data_root = std::path::Path::new(&cfg.database.path)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| ".".to_string());

    match tokio::net::TcpListener::bind(&addr).await {
        Ok(listener) => {
            let app = wem_kernel::server::build_app(
                db, agent_state, asset_data_root, &cfg.server.cors_origin,
            );
            println!("HTTP server on {}", addr);
            tokio::spawn(async move {
                if let Err(e) = axum::serve(listener, app).await {
                    eprintln!("HTTP server error: {}", e);
                }
            });
        }
        Err(e) => {
            eprintln!("⚠️  HTTP server 启动失败 ({}): {}，继续启动 CLI", addr, e);
        }
    }

    // ─── 前台启动 CLI TUI ──────────────────────────────────

    let model = cfg.agent.model.clone();
    wem_kernel::cli::run(runtime, model).await?;

    Ok(())
}
