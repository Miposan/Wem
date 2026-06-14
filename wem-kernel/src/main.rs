//! Wem Kernel — CLI 入口
//!
//! 子命令：
//!   `wem-kernel` / `wem-kernel chat` — HTTP server + 交互式 CLI（桌面默认）
//!   `wem-kernel serve`               — 纯 HTTP server（Electron / 移动端）

use std::sync::Arc;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "wem-kernel", version, about = "Wem knowledge engine")]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Start HTTP API server only (for Electron / mobile)
    Serve {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 6809)]
        port: u16,
    },
    /// Start HTTP server + interactive CLI (default)
    Chat,
}

fn build_provider(
    provider_type: &str,
    api_key: &str,
    base_url: &str,
    model: &str,
    max_tokens: u32,
    custom_headers: &std::collections::HashMap<String, String>,
) -> Arc<dyn wem_kernel::agent::provider::Provider> {
    match provider_type {
        "openai_compatible" => {
            let mut p = wem_kernel::agent::provider::openai_compatible::OpenAICompatibleProvider::with_headers(
                api_key.to_string(),
                base_url.to_string(),
                model.to_string(),
                custom_headers.clone(),
            );
            p = p.with_max_tokens(max_tokens);
            Arc::new(p)
        }
        _ => {
            let mut p = wem_kernel::agent::provider::anthropic_compatible::AnthropicProvider::new(api_key.to_string());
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
    let cli = Cli::parse();

    // ─── 加载配置 & 初始化 ──────────────────────────────────

    let cfg = wem_kernel::config::load();
    let db = wem_kernel::repo::init_db(&cfg.database.path)?;

    let default_provider = build_provider(
        &cfg.agent.provider,
        &cfg.agent.api_key,
        &cfg.agent.base_url,
        &cfg.agent.model,
        cfg.agent.max_tokens,
        &cfg.agent.custom_headers,
    );

    let model_registry = wem_kernel::agent::model_registry::ModelRegistry::single(
        default_provider,
        cfg.agent.model.clone(),
    );

    let mut registry = wem_kernel::agent::tools::ToolRegistry::new();
    if !cfg.agent.mcp_servers.is_empty() {
        match wem_kernel::agent::mcp::McpManager::connect_all(&cfg.agent.mcp_servers).await {
            Ok((_manager, mcp_tools)) => {
                for tool in mcp_tools {
                    registry.register(tool);
                }
            }
            Err(e) => eprintln!("MCP connection failed: {}", e),
        }
    }
    let tools = Arc::new(registry);
    // 生命周期 hooks（from config.agent.hooks，对标 Claude Code）
    let hooks = wem_kernel::agent::hooks::HookEngine::new(cfg.agent.hooks.clone());
    let runtime = Arc::new(wem_kernel::agent::runtime::AgentRuntime::new(
        Arc::new(wem_kernel::agent::session::SessionManager::with_db(db.clone())),
        model_registry,
        tools,
        200_000,
        Some(db.clone()),
        hooks,
    ));

    let agent_state = Arc::new(wem_kernel::agent::handler::AgentState {
        runtime: runtime.clone(),
        config_info: wem_kernel::agent::handler::AgentConfigInfo {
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

    // ─── 根据子命令启动 ──────────────────────────────────

    match cli.command.unwrap_or(Commands::Chat) {
        Commands::Serve { host, port } => {
            let addr = format!("{}:{}", host, port);
            let app = wem_kernel::server::build_app(
                db, agent_state, asset_data_root, &cfg.server.cors_origin,
            );
            println!("Wem Kernel serving on {}", addr);
            let listener = tokio::net::TcpListener::bind(&addr).await?;
            axum::serve(listener, app).await?;
        }
        Commands::Chat => {
            let addr = format!("{}:{}", cfg.server.host, cfg.server.port);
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
            wem_kernel::cli::run(runtime, cfg.agent.model.clone()).await?;
        }
    }

    Ok(())
}
