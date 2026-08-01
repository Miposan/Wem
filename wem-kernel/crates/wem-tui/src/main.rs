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
        /// 文档 ID
        doc_id: String,
    },
    /// 在文档中创建块（用于快速造数据验证）
    BlocksCreate {
        /// 文档 ID
        doc_id: String,
        /// 块内容
        content: String,
        /// 块类型（默认 paragraph）
        #[arg(long, default_value = "paragraph")]
        block_type: String,
        /// 列表缩进级别（可选，默认 0）
        #[arg(long)]
        indent: Option<u32>,
    },
    /// 列出文档的块（扁平）
    BlocksList {
        /// 文档 ID
        doc_id: String,
    },
    /// 全文搜索块内容
    Search {
        /// 搜索关键词
        query: String,
        /// 限定文档 ID（可选）
        #[arg(long)]
        doc: Option<String>,
    },
}

/// 构建全部端点 provider（路由层）：遍历 cfg.agent.providers 每个端点构建一个 Provider。
/// providers 为空时用内置默认端点（default_model 所属的内置 provider）。
fn build_providers(
    cfg: &wem_core::config::AgentConfig,
) -> Result<Vec<(Arc<dyn wem_core::agent::provider::Provider>, wem_core::agent::provider::provider_info::ProviderInfo)>, String> {
    use wem_core::agent::provider::provider_info::{self, ProviderInfo, WireApi};

    // 端点列表：用户配置的 providers；空 → 内置默认（default_model 所属端点）
    let infos: Vec<ProviderInfo> = if cfg.providers.is_empty() {
        let catalog = provider_info::built_in_providers();
        let hit = catalog
            .values()
            .find(|p| p.models.contains(&cfg.default_model))
            .cloned()
            .ok_or_else(|| {
                format!(
                    "默认模型 '{}' 不在任何内置 provider 的 models 中；\
                     请在 wem.toml 的 [[agent.providers]] 配置该模型",
                    cfg.default_model
                )
            })?;
        vec![hit]
    } else {
        cfg.providers.clone()
    };

    let mut providers = Vec::new();
    for info in infos {
        let api_key = info.api_key().unwrap_or_default();
        // headers：ProviderInfo（静态 + env）打底，config.custom_headers 覆盖
        let mut headers = info.headers_hashmap();
        for (k, v) in &cfg.custom_headers {
            headers.insert(k.clone(), v.clone());
        }
        // 端点默认模型（Provider 构造 fallback；实际由 session model 经路由覆盖）
        let endpoint_model = info.models.first().cloned().unwrap_or_else(|| cfg.default_model.clone());
        let provider: Arc<dyn wem_core::agent::provider::Provider> = match info.wire {
            WireApi::Chat => Arc::new(
                wem_core::agent::provider::llm_client::LlmClient::new(
                    api_key,
                    info.base_url.clone(),
                    endpoint_model,
                    cfg.max_tokens,
                    &headers,
                    info.thinking_field,
                ),
            ),
            WireApi::Responses => Arc::new(
                wem_core::agent::provider::responses_client::ResponsesClient::new(
                    api_key,
                    info.base_url.clone(),
                    endpoint_model,
                    cfg.max_tokens,
                    &headers,
                ),
            ),
            WireApi::AnthropicMessages => Arc::new(
                wem_core::agent::provider::anthropic_compatible::AnthropicProvider::new(api_key)
                    .with_base_url(info.base_url.clone())
                    .with_model(endpoint_model),
            ),
        };
        providers.push((provider, info));
    }
    Ok(providers)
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
                | Commands::BlocksCreate { .. }
                | Commands::BlocksList { .. }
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
    let model_registry = match build_providers(&cfg.agent) {
        Ok(providers) => wem_core::agent::model_registry::ModelRegistry::from_providers(
            providers,
            cfg.agent.default_model.clone(),
        ),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    };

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

    // knowledge 主存储：SQLite（权威数据源，查询走索引）
    let store = Arc::new(wem_core::knowledge::storage::SqliteStore::new(db.clone()));

    // Loro 多端同步（当前单机模式：None；未来启用时构造 LoroBackend 并注册同步路由）
    let sync_backend: Option<Arc<wem_core::knowledge::storage::LoroBackend>> = None;

    // ─── 根据子命令启动 ──────────────────────────────────

    match command {
        Commands::Serve { host, port } => {
            let addr = format!("{}:{}", host, port);
            let app = wem_daemon::build_app(
                agent_state, store.clone(), sync_backend.clone(), asset_data_root, &cfg.server.cors_origin,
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
                        agent_state, store.clone(), sync_backend.clone(), asset_data_root, &cfg.server.cors_origin,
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
            tui::run(runtime, model_registry.default_model().to_string(), store.clone()).await?;
        }

        // 知识库命令已在 main() 开头提前分派，这里不可达
        _ => unreachable!("知识库命令应提前返回"),
    }

    Ok(())
}

// ─── 知识库 CLI：直接操作 SQLite，不初始化 Agent ────────────────

fn handle_knowledge_command(command: Commands, db: wem_core::repo::Db) -> Result<(), Box<dyn std::error::Error>> {
    use wem_core::knowledge::storage::{BlockStore, DocumentStore};
    use wem_core::knowledge::model::{Block, Document};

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
                // 平铺语义：线性顺序 + 列表缩进显示
                for b in &blocks {
                    let indent = "  ".repeat(b.indent as usize);
                    let icon = block_type_icon(b.block_type.as_str());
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
                    println!("{indent}{icon} {content}");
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
        Commands::BlocksCreate { doc_id, content, block_type, indent } => {
            use wem_core::knowledge::model::BlockType;
            // 字符串 → BlockType（未知类型报错，避免写脏数据）
            let bt = match block_type.as_str() {
                "heading" => BlockType::Heading,
                "list" => BlockType::List,
                "list_item" => BlockType::ListItem,
                "blockquote" => BlockType::Blockquote,
                "callout" => BlockType::Callout,
                "table" => BlockType::Table,
                "paragraph" => BlockType::Paragraph,
                "code_block" => BlockType::CodeBlock,
                "math_block" => BlockType::MathBlock,
                "thematic_break" => BlockType::ThematicBreak,
                "image" => BlockType::Image,
                "audio" => BlockType::Audio,
                "video" => BlockType::Video,
                "iframe" => BlockType::Iframe,
                "embed" => BlockType::Embed,
                "file" => BlockType::File,
                "document_ref" => BlockType::DocumentRef,
                "database_ref" => BlockType::DatabaseRef,
                other => {
                    eprintln!("未知块类型: {}（可用: heading/list/paragraph/code_block/...）", other);
                    return Ok(());
                }
            };
            let now = uuid::Uuid::now_v7().to_string();
            let block_id = now.clone();
            let ts = now.clone();
            // heading 块带默认 level=2，其余空 properties
            let mut properties = serde_json::Map::new();
            if bt == BlockType::Heading {
                properties.insert("level".into(), serde_json::Value::from(2));
            }
            let block = Block {
                block_id: block_id.clone(),
                block_type: bt,
                properties,
                content: Some(content),
                ref_id: None,
                indent: indent.unwrap_or(0),
                doc_id: doc_id.clone(),
                created: ts.clone(),
                modified: ts,
                author: "user:cli".to_string(),
            };
            store.create_block(&block)?;
            println!("✓ 创建块: {} ({})", block.block_id, block.block_type.as_str());
        }
        Commands::BlocksList { doc_id } => {
            let blocks = store.list_blocks(&doc_id)?;
            if blocks.is_empty() {
                println!("（无块）");
            } else {
                for b in &blocks {
                    let content_preview: String = b.content.as_deref()
                        .unwrap_or("")
                        .chars().take(60).collect();
                    let indent = if b.indent > 0 {
                        format!(" indent={}", b.indent)
                    } else {
                        String::new()
                    };
                    println!("{} [{}]{}{}", b.block_id, b.block_type.as_str(), indent, content_preview);
                }
                println!("\n共 {} 个块", blocks.len());
            }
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

fn block_type_icon(bt: &str) -> &'static str {
    match bt {
        "heading" => "📌",
        "paragraph" => "📝",
        "list" => "📋",
        "list_item" => " •",
        "code_block" => "💻",
        "blockquote" => "💬",
        "callout" => "💡",
        "table" => "📊",
        "image" => "🖼️",
        "math_block" => "Σ",
        "thematic_break" => "───",
        _ => "▪",
    }
}
