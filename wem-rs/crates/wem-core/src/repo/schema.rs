//! SQLite Schema 定义
//!
//! 所有建表 DDL、索引、PRAGMA 配置集中管理。
//!
//! ## 表结构（Session 会话模型 + knowledge 系统）
//!
//! | 表 | 用途 |
//! |----|------|
//! | sessions / session_events | 会话：索引 + append-only 事件流本体 |
//! | knowledge_documents | 知识库文档树（Document 领域实体） |
//! | knowledge_blocks | 文档内容块（Block，逻辑平铺存储） |
//! | block_tree_index | 块树派生索引（可重建，非权威） |
//! | knowledge_blocks_fts | 全文搜索虚拟表 |
//!
//! 会话模型：事件流（session_events）是唯一真相，消息/摘要/内存态全是投影
//! （见 docs/02-chat-session-model.md）。老 agent_sessions/agent_messages 已退役。

// ─── PRAGMA 配置 ────────────────────────────────────────────────

/// SQLite 连接时执行的 PRAGMA 语句
///
/// - journal_mode = WAL：写前日志，支持并发读写
/// - foreign_keys = ON：启用外键约束
/// - busy_timeout = 5000：锁等待 5 秒
/// - cache_size = -64000：64MB 缓存
/// - synchronous = NORMAL：WAL 模式下足够安全
pub const PRAGMAS: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;
PRAGMA cache_size = -64000;
PRAGMA synchronous = NORMAL;
"#;

// ─── sessions 表（元数据索引，列表专用）────────────────────────

/// 会话索引行：标题/时间/消息数等列表元数据，从事件流可重建（非权威）。
pub const CREATE_SESSIONS_TABLE: &str = r#"
CREATE TABLE IF NOT EXISTS sessions (
    id            TEXT PRIMARY KEY,                -- UUID v4
    workspace     TEXT NOT NULL DEFAULT '',        -- 绑定的工作目录（空 = 全局 session）
    title         TEXT NOT NULL DEFAULT '',        -- 从首条 user 消息派生
    message_count INTEGER NOT NULL DEFAULT 0,     -- message 事件计数（列表显示用）
    created_at    TEXT NOT NULL,                  -- ISO 8601
    updated_at    TEXT NOT NULL                   -- ISO 8601
);
"#;

pub const CREATE_SESSIONS_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS idx_sessions_updated ON sessions(updated_at DESC);",
    "CREATE INDEX IF NOT EXISTS idx_sessions_workspace ON sessions(workspace);",
];

// ─── session_events 表（事件流本体，唯一真相，只追加）──────────

/// 会话事件流：append-only，seq 单调递增，单 daemon 单写者（顺序即因果）。
/// 消息/摘要/内存态全部是本表的投影；压缩以 compact_boundary 追加，不改写历史。
pub const CREATE_SESSION_EVENTS_TABLE: &str = r#"
CREATE TABLE IF NOT EXISTS session_events (
    session_id TEXT NOT NULL,
    seq        INTEGER NOT NULL,               -- 会话内单调递增
    type       TEXT NOT NULL,                  -- session_meta/loop_start/loop_end/message/compact_boundary
    actor      TEXT,                           -- 发言人："user" 或 "main"（控制事件可空）
    data       TEXT NOT NULL,                  -- JSON: 事件载荷（Message / 元信息）
    created_at TEXT NOT NULL,                  -- ISO 8601
    PRIMARY KEY (session_id, seq)
);
"#;

pub const CREATE_SESSION_EVENTS_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS idx_session_events_type ON session_events(session_id, type);",
];

// ─── background_tasks 表（后台 bash 登记，编队登记的哑进程一类）──

/// 后台 bash 的元数据登记（无事件流——哑进程没有事件，元数据行足够）。
/// 智能后台单元（Sub agent）不走本表：持久登记在 session 流边界事件
/// （TaskForked/TaskSettled）+ task_events 私有流（见 docs/agent-loop/02 fork 章）。
/// 重启恢复：running 行 → interrupted（进程随旧 daemon 已死，kill_on_drop）
pub const CREATE_BACKGROUND_TASKS_TABLE: &str = r#"
CREATE TABLE IF NOT EXISTS background_tasks (
    id              TEXT PRIMARY KEY,
    origin_session  TEXT NOT NULL,             -- 归属会话（回流目标 / 编队枚举键）
    summary         TEXT NOT NULL,             -- 用户可见摘要（bash = 命令串）
    status          TEXT NOT NULL,             -- running / done / failed / cancelled / interrupted
    outcome_summary TEXT,                      -- 落定说明（输出尾部等）
    started_at      TEXT NOT NULL,             -- ISO 8601
    settled_at      TEXT                       -- ISO 8601
);
"#;

pub const CREATE_BACKGROUND_TASKS_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS idx_background_tasks_session ON background_tasks(origin_session);",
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
/// 逻辑平铺存储：块按 sort 线性顺序，无物理父子。树关系由派生索引
/// block_tree_index 表达（标题区间/列表缩进推导，写入时物化，可重建）。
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
/// 纯派生：任何时候可从 knowledge_blocks 全量重建，不是权威数据。
/// 查询树关系（折叠/大纲/子块）走此表；编辑只改 knowledge_blocks。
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

// ─── agents / agent_events 表（子 agent：登记 + 执行存档）──────

/// 子 agent 登记（枚举与重启恢复）。与 background_tasks 解耦——
/// 智能执行体与哑进程是两个概念，见 docs/agent-loop/05。
/// 重启恢复：running 行 → interrupted（执行随旧 daemon 已死）
pub const CREATE_AGENTS_TABLE: &str = r#"
CREATE TABLE IF NOT EXISTS agents (
    id             TEXT PRIMARY KEY,
    origin_session TEXT NOT NULL,             -- 归属会话
    parent         TEXT NOT NULL,             -- 启动者 agent id（恒 "main"）
    summary        TEXT NOT NULL,             -- 任务摘要（列表展示）
    status         TEXT NOT NULL,             -- running / done / failed / cancelled / interrupted
    outcome_summary TEXT,                     -- 落定摘要（结果尾部）
    started_at     TEXT NOT NULL,             -- ISO 8601
    settled_at     TEXT                       -- ISO 8601
);
"#;

pub const CREATE_AGENTS_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS idx_agents_session ON agents(origin_session);",
];

/// 子 agent 的执行存档（与 session_events 同构；不进会话叙事，
/// 事后查看用 agent_log / UI 展开）
pub const CREATE_AGENT_EVENTS_TABLE: &str = r#"
CREATE TABLE IF NOT EXISTS agent_events (
    agent_id   TEXT NOT NULL,
    seq        INTEGER NOT NULL,               -- agent 内单调递增
    type       TEXT NOT NULL,
    actor      TEXT,
    data       TEXT NOT NULL,                  -- JSON: SessionEvent 载荷
    created_at TEXT NOT NULL,
    PRIMARY KEY (agent_id, seq)
);
"#;
