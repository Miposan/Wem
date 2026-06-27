//! Wem Kernel — CLI 入口
//!
//! 子命令：
//!   `wem-kernel` / `wem-kernel chat` — HTTP server + 交互式 CLI（桌面默认）
//!   `wem-kernel serve`               — 纯 HTTP server（Electron / 移动端）

mod cli;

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

fn build_provider(cfg: &wem_core::config::AgentConfig) -> Result<Arc<dyn wem_core::agent::provider::Provider>, String> {
    use std::collections::HashMap;
    use wem_core::agent::provider::provider_info::{self, ProviderInfo, WireApi};

    // 用户自定义 provider 转 HashMap（id → ProviderInfo）
    let user_providers: HashMap<String, ProviderInfo> = cfg
        .providers
        .iter()
        .map(|p| (p.id.clone(), p.clone()))
        .collect();

    // resolve：内置表 + 用户配置合并后查找；找不到直接报错（不 fallback）
    let info = provider_info::resolve(&cfg.provider, &user_providers).ok_or_else(|| {
        format!(
            "未知 provider '{}'。内置: glm/deepseek/kimi/qwen/openrouter/claude/ollama；\
             或在 wem.toml 的 [[providers]] 自定义",
            cfg.provider
        )
    })?;

    // config 显式字段覆盖 ProviderInfo（wem.toml 里直接写的值优先）
    let api_key = if !cfg.api_key.is_empty() {
        cfg.api_key.clone()
    } else {
        info.api_key().unwrap_or_default()
    };
    let base_url = if !cfg.base_url.is_empty() {
        cfg.base_url.clone()
    } else {
        info.base_url.clone()
    };
    // headers：ProviderInfo（静态 + env）打底，config.custom_headers 覆盖
    let mut headers = info.headers_hashmap();
    for (k, v) in &cfg.custom_headers {
        headers.insert(k.clone(), v.clone());
    }

    Ok(match info.wire {
        WireApi::Chat | WireApi::Responses => {
            Arc::new(wem_core::agent::provider::llm_client::LlmClient::new(
                api_key,
                base_url,
                cfg.model.clone(),
                cfg.max_tokens,
                &headers,
                info.thinking_field,
            ))
        }
        WireApi::AnthropicMessages => {
            let p = wem_core::agent::provider::anthropic_compatible::AnthropicProvider::new(api_key)
                .with_base_url(base_url)
                .with_model(cfg.model.clone());
            Arc::new(p)
        }
    })
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    // ─── 加载配置 & 初始化 ──────────────────────────────────

    let cfg = wem_core::config::load();
    let db = wem_core::repo::init_db(&cfg.database.path)?;

    let default_provider = match build_provider(&cfg.agent) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };

    let model_registry = wem_core::agent::model_registry::ModelRegistry::single(
        default_provider,
        cfg.agent.model.clone(),
    );

    let mut registry = wem_core::agent::tools::ToolRegistry::new();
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
    let tools = Arc::new(registry);
    // 生命周期 hooks（from config.agent.hooks，对标 Claude Code）
    let hooks = wem_core::agent::hooks::HookEngine::new(cfg.agent.hooks.clone());
    let runtime = Arc::new(wem_core::agent::runtime::AgentRuntime::new(
        Arc::new(wem_core::agent::session::SessionManager::with_db(db.clone())),
        model_registry,
        tools,
        200_000,
        Some(db.clone()),
        hooks,
    ));

    let agent_state = Arc::new(wem_daemon::AgentState {
        runtime: runtime.clone(),
        config_info: wem_daemon::AgentConfigInfo {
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

    // knowledge CRDT 后端：启动从磁盘加载快照，后台定期持久化，并作为同步网关权威
    let backend = Arc::new(wem_core::knowledge::storage::LoroBackend::new(&asset_data_root));

    // 后台定期持久化（每 5s 落盘 index + 已加载 content；CRDT 快照冷启动兜底）
    {
        let b = backend.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                let bb = b.clone();
                if let Err(e) = tokio::task::spawn_blocking(move || bb.persist_all()).await {
                    eprintln!("knowledge persist join error: {e}");
                }
            }
        });
    }

    // ─── 根据子命令启动 ──────────────────────────────────

    match cli.command.unwrap_or(Commands::Chat) {
        Commands::Serve { host, port } => {
            let addr = format!("{}:{}", host, port);
            let app = wem_daemon::build_app(
                agent_state, backend.clone(), asset_data_root, &cfg.server.cors_origin,
            );
            println!("Wem Kernel serving on {}", addr);
            let listener = tokio::net::TcpListener::bind(&addr).await?;
            axum::serve(listener, app).await?;
        }
        Commands::Chat => {
            let addr = format!("{}:{}", cfg.server.host, cfg.server.port);
            match tokio::net::TcpListener::bind(&addr).await {
                Ok(listener) => {
                    let app = wem_daemon::build_app(
                        agent_state, backend.clone(), asset_data_root, &cfg.server.cors_origin,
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
            cli::run(runtime, cfg.agent.model.clone()).await?;
        }
    }

    Ok(())
}
