//! SQLite Schema 定义
//!
//! 所有建表 DDL、索引、PRAGMA 配置集中管理。
//!
//! ## 表结构（新 knowledge 系统 + agent session 持久化）
//!
//! | 表 | 用途 |
//! |----|------|
//! | `agent_sessions` / `agent_messages` | Agent 会话持久化 |
//! | `knowledge_documents` | 知识库文档树（Document 领域实体） |
//! | `knowledge_blocks` | 文档内容块（Block，逻辑平铺存储） |
//! | `block_tree_index` | 块树派生索引（可重建，非权威） |
//! | `knowledge_blocks_fts` | 全文搜索虚拟表 |
//!
//! 老 block 系统（blocks/operations/changes/snapshots/tags）已随「平铺存储」重构删除。

// ─── PRAGMA 配置 ────────────────────────────────────────────────

/// SQLite 连接时执行的 PRAGMA 语句
///
/// - `journal_mode = WAL`：写前日志，支持并发读写
/// - `foreign_keys = ON`：启用外键约束
/// - `busy_timeout = 5000`：锁等待 5 秒
/// - `cache_size = -64000`：64MB 缓存
/// - `synchronous = NORMAL`：WAL 模式下足够安全
pub const PRAGMAS: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;
PRAGMA cache_size = -64000;
PRAGMA synchronous = NORMAL;
"#;

// ─── agent_sessions 表 ────────────────────────────────────────────

/// Agent 会话表（持久化 AI 对话上下文）
pub const CREATE_AGENT_SESSIONS_TABLE: &str = r#"
CREATE TABLE IF NOT EXISTS agent_sessions (
    id                  TEXT PRIMARY KEY,                -- UUID v4
    model               TEXT NOT NULL DEFAULT '',         -- 模型名（空=使用 Provider 默认）
    temperature         REAL NOT NULL DEFAULT 0.3,
    max_context_tokens  INTEGER,                         -- 上下文窗口上限（NULL=使用运行时默认）
    system_prompt       TEXT,                             -- 自定义系统提示（NULL=使用默认）
    working_dir         TEXT NOT NULL DEFAULT '.',         -- 工作目录
    created_at          TEXT NOT NULL,                   -- ISO 8601
    updated_at          TEXT NOT NULL                    -- ISO 8601
);
"#;

pub const CREATE_AGENT_SESSIONS_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS idx_agent_sessions_updated ON agent_sessions(updated_at DESC);",
];

// ─── agent_messages 表 ────────────────────────────────────────────

/// Agent 消息表（每条对话消息）
pub const CREATE_AGENT_MESSAGES_TABLE: &str = r#"
CREATE TABLE IF NOT EXISTS agent_messages (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id  TEXT NOT NULL,
    seq         INTEGER NOT NULL,               -- 消息序号（会话内递增）
    role        TEXT NOT NULL,                   -- system / user / assistant
    content     TEXT NOT NULL,                   -- JSON: Vec<ContentBlock>
    created_at  TEXT NOT NULL,                   -- ISO 8601
    FOREIGN KEY (session_id) REFERENCES agent_sessions(id) ON DELETE CASCADE
);
"#;

pub const CREATE_AGENT_MESSAGES_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS idx_agent_messages_session ON agent_messages(session_id, seq);",
];

// ─── knowledge_documents 表 ──────────────────────────────────────

/// 知识库文档索引表（Document 领域实体）
pub const CREATE_KNOWLEDGE_DOCUMENTS_TABLE: &str = r#"
CREATE TABLE IF NOT EXISTS knowledge_documents (
    doc_id          TEXT PRIMARY KEY,
    title           TEXT NOT NULL DEFAULT '',
    icon            TEXT,
    parent_doc_id   TEXT,
    file_ids        TEXT NOT NULL DEFAULT '[]',
    tags            TEXT NOT NULL DEFAULT '[]',
    created         TEXT NOT NULL,
    modified        TEXT NOT NULL,
    author          TEXT NOT NULL DEFAULT 'system',
    permission      TEXT
);
"#;

pub const CREATE_KNOWLEDGE_DOCUMENTS_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS idx_kdocs_parent ON knowledge_documents(parent_doc_id);",
    "CREATE INDEX IF NOT EXISTS idx_kdocs_modified ON knowledge_documents(modified DESC);",
];

// ─── knowledge_blocks 表 ─────────────────────────────────────────

/// 知识库内容块表（Block 领域实体）
///
/// 逻辑平铺存储：块按 `sort` 线性顺序，无物理父子。树关系由派生索引
/// `block_tree_index` 表达（标题区间/列表缩进推导，写入时物化，可重建）。
pub const CREATE_KNOWLEDGE_BLOCKS_TABLE: &str = r#"
CREATE TABLE IF NOT EXISTS knowledge_blocks (
    block_id        TEXT PRIMARY KEY,
    doc_id          TEXT NOT NULL,
    block_type      TEXT NOT NULL,
    content         TEXT,
    properties      TEXT NOT NULL DEFAULT '{}',
    ref_id          TEXT,
    sort            TEXT NOT NULL DEFAULT 'a0',
    indent          INTEGER NOT NULL DEFAULT 0,
    created         TEXT NOT NULL,
    modified        TEXT NOT NULL,
    author          TEXT NOT NULL DEFAULT 'system'
);
"#;

pub const CREATE_KNOWLEDGE_BLOCKS_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS idx_kblocks_doc ON knowledge_blocks(doc_id);",
    "CREATE INDEX IF NOT EXISTS idx_kblocks_doc_sort ON knowledge_blocks(doc_id, sort);",
    "CREATE INDEX IF NOT EXISTS idx_kblocks_type ON knowledge_blocks(doc_id, block_type);",
    "CREATE INDEX IF NOT EXISTS idx_kblocks_modified ON knowledge_blocks(modified DESC);",
];

// ─── block_tree_index 派生索引表（树关系，可重建）────────────────

/// 块树派生索引：标题区间/列表缩进推导的父块与层级。
///
/// **纯派生**：任何时候可从 `knowledge_blocks` 全量重建，不是权威数据。
/// 查询树关系（折叠/大纲/子块）走此表；编辑只改 `knowledge_blocks`。
pub const CREATE_BLOCK_TREE_INDEX_TABLE: &str = r#"
CREATE TABLE IF NOT EXISTS block_tree_index (
    block_id  TEXT PRIMARY KEY,
    doc_id    TEXT NOT NULL,
    parent_id TEXT,
    level     INTEGER NOT NULL DEFAULT 0,
    hpath     TEXT NOT NULL DEFAULT ''
);
"#;

pub const CREATE_BLOCK_TREE_INDEX_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS idx_tree_parent ON block_tree_index(parent_id);",
];

/// 知识库全文搜索虚拟表
pub const CREATE_KNOWLEDGE_FTS_TABLE: &str = r#"
CREATE VIRTUAL TABLE IF NOT EXISTS knowledge_blocks_fts USING fts5(
    block_id, doc_id, content,
    tokenize='unicode61'
);
"#;
