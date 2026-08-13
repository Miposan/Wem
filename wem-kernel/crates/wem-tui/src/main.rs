//! Wem Kernel — CLI 入口
//!
//! 子命令：
//!   `wem-kernel` / `wem-kernel chat` — HTTP server + 交互式 CLI（桌面默认）
//!   `wem-kernel serve`               — 纯 HTTP server（Electron / 移动端）

mod tui;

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

    // ─── 知识库 CLI（直接操作 SQLite，不走网络）──────────────────
    /// 列出所有文档
    DocsList,
    /// 创建文档
    DocsCreate {
        /// 文档标题
        title: String,
        /// 父文档 ID（可选）
        #[arg(long)]
        parent: Option<String>,
        /// 图标（可选）
        #[arg(long)]
        icon: Option<String>,
    },
    /// 显示文档内容（块树）
    DocsShow {
        /// 文档 ID
        doc_id: String,
    },
    /// 重命名文档
    DocsRename {
        /// 文档 ID
        doc_id: String,
        /// 新标题
        title: String,
    },
    /// 删除文档（级联子孙）
    DocsDelete {

        doc_id: String,
    },
    /// 全文搜索块内容
    Search {
        query: String,
        /// 限定文档 ID（可选）
        #[arg(long)]
        doc: Option<String>,
    },
}


impl Commands {
    /// 判断是否是知识库 CLI 子命令（轻量路径，不初始化 Agent）
    fn is_knowledge_command(&self) -> bool {
        matches!(
            self,
            Commands::DocsList
                | Commands::DocsCreate { .. }
                | Commands::DocsShow { .. }
                | Commands::DocsRename { .. }
                | Commands::DocsDelete { .. }
                | Commands::Search { .. }
        )
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    let command = cli.command.unwrap_or(Commands::Chat);

    // ─── 知识库 CLI：轻量路径（只初始化 SQLite，不走 Agent）──
    // 直接操作权威数据源，用于快速验证笔记系统
    if command.is_knowledge_command() {
        // 脚本场景静默启动日志（config::load / init_db 检查此变量）
        // safety: main() 入口、单线程阶段设置，无并发竞争
        unsafe { std::env::set_var("WEM_QUIET", "1"); }
        let cfg = wem_core::config::load();
        let db = wem_core::repo::init_db(&cfg.database.path)?;
        return handle_knowledge_command(command, db);
    }

    // ─── 加载配置 & 初始化 ──────────────────────────────────

    let cfg = wem_core::config::load();
    let db = wem_core::repo::init_db(&cfg.database.path)?;

    // 路由层：构建全部端点 provider → 多模型路由表（模型名 → 端点）
    let model_registry = match wem_core::agent::provider::build_from_config(&cfg.agent) {
        Ok(providers) => wem_core::agent::model_registry::ModelRegistry::from_providers(
            providers,
            cfg.agent.default_model.clone(),
        ),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };

    // knowledge 主存储：SQLite（权威数据源）。提前构造——agent 知识库工具（doc_*）
    // 需要注入 store 才能读写文档块，必须在 tools 被 move 进 runtime 之前 set_store。
    let store = Arc::new(wem_core::knowledge::storage::SqliteStore::new(db.clone()));

    let mut registry = wem_core::agent::tools::ToolRegistry::new();
    registry.set_store(store.clone()); // 注入知识库存储，供 doc_* 工具访问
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
        model_registry.clone(), // clone 保留给 AgentState / tui::run（显示默认模型/端点）
        tools,
        200_000,
        Some(db.clone()),
        hooks,
    ));

    let agent_state = Arc::new(wem_daemon::AgentState {
        runtime: runtime.clone(),
        config_info: wem_daemon::AgentConfigInfo {
            provider: model_registry.default().info.id.clone(),
            model: model_registry.default_model().to_string(),
            max_tokens: cfg.agent.max_tokens,
            max_context_tokens: 200_000,
        },
    });

    let asset_data_root = std::path::Path::new(&cfg.database.path)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| ".".to_string());

    // Loro 多端同步（当前单机模式：None；未来启用时构造 LoroBackend 并注册同步路由）
    let sync_backend: Option<Arc<wem_core::knowledge::storage::LoroBackend>> = None;

    // ─── 根据子命令启动 ──────────────────────────────────

    match command {
        Commands::Serve { host, port } => {
            let addr = format!("{}:{}", host, port);
            let app = wem_daemon::build_app(
                agent_state, store.clone(), sync_backend.clone(), asset_data_root, &cfg.server.cors_origin,
            );
            println!("Wem daemon serving on {}", addr);
            let listener = tokio::net::TcpListener::bind(&addr).await?;
            // 常驻 daemon：serve 阻塞直到进程被终止，关客户端不影响
            axum::serve(listener, app).await?;
        }
        Commands::Chat => {
            // 确保 daemon 在跑（不在就 spawn `wem-kernel serve` 拉起）
            let port = cfg.server.port;
            if let Err(e) = ensure_daemon(port).await {
                eprintln!("{e}");
                std::process::exit(1);
            }
            // 从 config 设置 TUI 配色方案（空 = 默认 tokyo-night）
            if !cfg.theme.is_empty() {
                tui::ui::theme::set(tui::ui::theme::Theme::from_name(&cfg.theme));
            }
            // CLI 走 WS 连 daemon（独立常驻进程，关 CLI 不影响 daemon / 桌面端）
            let ws_url = format!("ws://127.0.0.1:{port}/ws");
            let client: Arc<dyn tui::daemon_api::DaemonApi> =
                match tui::ws_client::AgentClient::connect(&ws_url).await {
                    Ok(c) => Arc::new(c),
                    Err(e) => {
                        eprintln!("连 daemon 失败 ({ws_url}): {e}");
                        std::process::exit(1);
                    }
                };
            tui::run(client, model_registry.default_model().to_string()).await?;
        }

        // 知识库命令已在 main() 开头提前分派，这里不可达
        _ => unreachable!("知识库命令应提前返回"),
    }

    Ok(())
}

/// 探活：TCP 能否连上本地端口（能连上 = daemon 在监听）。
async fn is_daemon_running(port: u16) -> bool {
    tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok()
}

/// 确保 daemon 在跑：探活失败则 spawn `wem-kernel serve` 子进程，轮询等 ready。
/// daemon 是独立常驻进程，不随 CLI 退出（关 CLI 后桌面端仍可用）。
async fn ensure_daemon(port: u16) -> Result<(), String> {
    if is_daemon_running(port).await {
        return Ok(());
    }
    let exe = std::env::current_exe().map_err(|e| format!("找不到当前可执行文件: {e}"))?;
    std::process::Command::new(&exe)
        .args(["serve", "--port", &port.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| format!("拉起 daemon 失败 ({exe:?}): {e}"))?;
    // 轮询等 ready（最多 10 秒）
    for _ in 0..100 {
        if is_daemon_running(port).await {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    Err(format!("daemon 启动超时（端口 {port} 未就绪）"))
}

// ─── 知识库 CLI：直接操作 SQLite，不初始化 Agent ────────────────

fn handle_knowledge_command(command: Commands, db: wem_core::repo::Db) -> Result<(), Box<dyn std::error::Error>> {
    use wem_core::knowledge::storage::{BlockStore, DocumentStore};
    use wem_core::knowledge::model::Document;

    let store = wem_core::knowledge::storage::SqliteStore::new(db);

    match command {
        Commands::DocsList => {
            let docs = store.list_all_documents()?;
            if docs.is_empty() {
                println!("（空）还没有文档");
            } else {
                for d in &docs {
                    let icon = d.icon.as_deref().unwrap_or("📄");
                    // 按字符截断预览（非 ASCII id 也不会字节越界 panic）
                    let parent = d.parent_doc_id.as_deref()
                        .map(|p| format!(" ← {}", p.chars().take(8).collect::<String>()))
                        .unwrap_or_default();
                    println!("{} {} {}{}", icon, d.doc_id, d.title, parent);
                }
                println!("\n共 {} 篇文档", docs.len());
            }
        }
        Commands::DocsCreate { title, parent, icon } => {
            let doc_id = uuid::Uuid::now_v7().to_string();
            let now = doc_id.clone();
            let doc = Document {
                doc_id: doc_id.clone(),
                title,
                icon,
                file_ids: Vec::new(),
                tags: Vec::new(),
                parent_doc_id: parent,
                created: now.clone(),
                modified: now,
                author: "user:local".to_string(),
                permission: None,
            };
            store.create_document(&doc)?;
            println!("✓ 创建文档: {} ({})", doc.title, doc.doc_id);
        }
        Commands::DocsShow { doc_id } => {
            let doc = store.get_document(&doc_id)?
                .ok_or_else(|| format!("文档不存在: {}", doc_id))?;
            let icon = doc.icon.as_deref().unwrap_or("📄");
            println!("{} {}\n", icon, doc.title);
            println!("ID:     {}", doc.doc_id);
            println!("Created: {}", doc.created);
            if !doc.tags.is_empty() {
                println!("Tags:   {}", doc.tags.join(", "));
            }
            println!("\n--- 内容 ---\n");
            let blocks = store.list_blocks(&doc_id)?;
            if blocks.is_empty() {
                println!("（空文档）");
            } else {
                for b in &blocks {
                    let indent = "  ".repeat(b.indent as usize);
                    let content: String = b
                        .content
                        .as_deref()
                        .unwrap_or("")
                        .lines()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(70)
                        .collect();
                    println!("{indent}[{}] {content}", b.block_type.as_str());
                }
            }
        }
        Commands::DocsRename { doc_id, title } => {
            store.rename_document(&doc_id, &title)?;
            println!("✓ 重命名: {}", title);
        }
        Commands::DocsDelete { doc_id } => {
            store.delete_document(&doc_id)?;
            println!("✓ 已删除: {}", doc_id);
        }
        Commands::Search { query, doc } => {
            let hits = store.search_blocks(&query, doc.as_deref(), 20)?;
            if hits.is_empty() {
                println!("未找到匹配 \"{}\" 的块", query);
            } else {
                for b in &hits {
                    let content_preview: String = b.content.as_deref()
                        .unwrap_or("")
                        .chars().take(80).collect();
                    println!("{} [{}] doc={} {}",
                        b.block_id,
                        b.block_type.as_str(),
                        b.doc_id,
                        content_preview);
                }
                println!("\n命中 {} 个块", hits.len());
            }
        }
        // Serve / Chat 在这里不可达（已被 is_knowledge_command 过滤）
        _ => unreachable!(),
    }

    Ok(())
}

// ─── 块渲染辅助 ──────────────────────────────────────────────

