//! SQLite Schema 定义
//!
//! 所有建表 DDL、索引、PRAGMA 配置集中管理。
//!
//! ## 表结构（Session 会话模型 + knowledge 系统）
//!
//! | 表 | 用途 |
//! |----|------|
//! | sessions / agent_messages | 会话：索引 + append-only 消息历史 |
//! | agents / background_tasks | Agent 当前状态与后台执行登记 |
//! | knowledge_documents | 知识库文档树（Document 领域实体） |
//! | knowledge_blocks | 文档内容块（Block，逻辑平铺存储） |
//! | block_tree_index | 块树派生索引（可重建，非权威） |
//! | knowledge_blocks_fts | 全文搜索虚拟表 |
//!
//! 会话模型：消息历史只保存消息与投影边界；配置和生命周期走当前状态表。
//! 旧 agent_sessions 全量重写模式已退役（agent_messages 是现行消息历史表）。
//!
//! ## 外键与级联：PRAGMA 已开，约束尚未建立
//!
//! 连接建立时执行 PRAGMA foreign_keys = ON，但下面所有 CREATE TABLE 都没有
//! FOREIGN KEY 约束——这条 PRAGMA 当前不约束任何一行。表是随功能一张张长起来
//! 的，补约束要重建表并迁移已有库（SQLite 的 ALTER TABLE 不能追加外键），不是
//! 「顺手加一句 DDL」。所以现状是：级联删除与引用完整性全部靠应用层，数据库
//! 不兜底——写漏一处就会留下孤儿行，读的时候按 id 查不到父，静默。
//!
//! | 关系 | 应用层在哪保证 |
//! |------|----------------|
//! | knowledge_documents → knowledge_blocks / block_tree_index / knowledge_blocks_fts | knowledge/storage/sqlite/documents.rs 的 delete_document 逐表 DELETE |
//! | sessions / agents → agent_messages / agent_history_ops / agent_inputs / background_tasks | repo/session_repo.rs 的 delete_session_facts、repo/agent_repo.rs 的 release_agent |
//!
//! 补约束的迁移（未做，见 docs/10-knowledge/02-storage.md 第七节）：建带外键的
//! 新表 → 拷数据（顺带清孤儿行）→ 删旧表 → 改名 → 重建索引，全程一个事务，
//! 由 PRAGMA user_version 判版本触发——这套版本控制机制在 repo/init.rs 里还没有。

// ─── PRAGMA 配置 ────────────────────────────────────────────────

/// SQLite 连接时执行的 PRAGMA 语句
///
/// - journal_mode = WAL：写前日志，支持并发读写
/// - foreign_keys = ON：启用外键检查。注意本文件的 CREATE TABLE 都还没有
///   FOREIGN KEY 约束，它当前不约束任何行；级联删除靠应用层（见模块文档
///   「外键与级联」）
/// - busy_timeout = 5000：锁等待 5 秒
/// - cache_size = -64000：64MB 缓存
/// - synchronous = NORMAL：WAL 模式下足够安全
pub(crate) const PRAGMAS: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;
PRAGMA cache_size = -64000;
PRAGMA synchronous = NORMAL;
"#;

// ─── sessions 表（元数据索引，列表专用）────────────────────────

/// 会话索引行：标题/时间/消息数等列表元数据，从事件流可重建（非权威）。
pub(crate) const CREATE_SESSIONS_TABLE: &str = r#"
CREATE TABLE IF NOT EXISTS sessions (
    id            TEXT PRIMARY KEY,                -- UUID v4
    workspace     TEXT NOT NULL DEFAULT '',        -- 绑定的工作目录（空 = 全局 session）
    title         TEXT NOT NULL DEFAULT '',        -- 从首条 user 消息派生
    message_count INTEGER NOT NULL DEFAULT 0,     -- message 事件计数（列表显示用）
    created_at    TEXT NOT NULL,                  -- ISO 8601
    updated_at    TEXT NOT NULL                   -- ISO 8601
);
"#;

pub(crate) const CREATE_SESSIONS_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS idx_sessions_updated ON sessions(updated_at DESC);",
    "CREATE INDEX IF NOT EXISTS idx_sessions_workspace ON sessions(workspace);",
];

// ─── agent_messages 表（Message 历史本体，只追加）────────────

/// Message 历史：append-only，seq 单调递增。
pub(crate) const CREATE_AGENT_MESSAGE_LOG_TABLE: &str = r#"
CREATE TABLE IF NOT EXISTS agent_messages (
    agent_id   TEXT NOT NULL,
    seq        INTEGER NOT NULL,               -- Agent 内单调递增
    type       TEXT NOT NULL,                  -- Message kind（查询索引）
    payload    TEXT NOT NULL,                  -- JSON: Message
    created_at TEXT NOT NULL,                  -- ISO 8601
    created_at_ms INTEGER NOT NULL DEFAULT 0,  -- UTC Unix 毫秒（筛选索引）
    PRIMARY KEY (agent_id, seq)
);
"#;

pub(crate) const CREATE_AGENT_MESSAGE_LOG_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS idx_agent_messages_type ON agent_messages(agent_id, type);",
    "CREATE INDEX IF NOT EXISTS idx_agent_messages_time ON agent_messages(agent_id, created_at_ms);",
];

// ─── agent_history_ops 表（辅助历史操作，不是 Message）──────────

pub(crate) const CREATE_AGENT_HISTORY_OPS_TABLE: &str = r#"
CREATE TABLE IF NOT EXISTS agent_history_ops (
    agent_id     TEXT NOT NULL,
    seq          INTEGER NOT NULL,
    at_seq       INTEGER NOT NULL,
    type         TEXT NOT NULL,
    payload      TEXT NOT NULL,
    created_at   TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (agent_id, seq)
);
"#;

pub(crate) const CREATE_AGENT_HISTORY_OPS_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS idx_agent_history_ops_at ON agent_history_ops(agent_id, at_seq, seq);",
];

// ─── agent_inputs 表（待处理输入，非对话历史）──────────────────

/// 忙时尚未进入对话的用户输入。领取后删除；进入对话时另写 Message。
pub(crate) const CREATE_AGENT_INPUTS_TABLE: &str = r#"
CREATE TABLE IF NOT EXISTS agent_inputs (
    id         TEXT PRIMARY KEY,
    agent_id   TEXT NOT NULL,
    delivery   TEXT NOT NULL,
    message    TEXT NOT NULL,
    created_at TEXT NOT NULL
);
"#;

pub(crate) const CREATE_AGENT_INPUTS_INDEXES: &[&str] =
    &["CREATE INDEX IF NOT EXISTS idx_agent_inputs_agent ON agent_inputs(agent_id, created_at);"];

// ─── background_tasks 表（后台 bash 登记，编队登记的哑进程一类）──

/// 后台 bash 的元数据登记（无事件流——哑进程没有事件，元数据行足够）。
/// 智能后台单元（Sub agent）不走本表：登记在 agents 表，执行存档走
/// agent_messages（键 = 子 agent id）。
/// 重启恢复：running 行 → interrupted（进程随旧 daemon 已死，kill_on_drop）
pub(crate) const CREATE_BACKGROUND_TASKS_TABLE: &str = r#"
CREATE TABLE IF NOT EXISTS background_tasks (
    id              TEXT PRIMARY KEY,
    origin_session  TEXT NOT NULL,             -- 归属会话（回流目标 / 编队枚举键）
    origin_agent    TEXT NOT NULL DEFAULT 'main', -- 发起后台命令的 agent
    summary         TEXT NOT NULL,             -- 用户可见摘要（bash = 命令串）
    status          TEXT NOT NULL,             -- running / done / failed-command / failed-output / cancelled / interrupted
    outcome_summary TEXT,                      -- 落定说明或结构化失败详情
    started_at      TEXT NOT NULL,             -- ISO 8601
    settled_at      TEXT                       -- ISO 8601
);
"#;

pub(crate) const CREATE_BACKGROUND_TASKS_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS idx_background_tasks_session ON background_tasks(origin_session);",
];

// ─── knowledge_documents 表 ──────────────────────────────────────

/// 知识库文档索引表（Document 领域实体）
pub(crate) const CREATE_KNOWLEDGE_DOCUMENTS_TABLE: &str = r#"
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

pub(crate) const CREATE_KNOWLEDGE_DOCUMENTS_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS idx_kdocs_parent ON knowledge_documents(parent_doc_id);",
    "CREATE INDEX IF NOT EXISTS idx_kdocs_modified ON knowledge_documents(modified DESC);",
];

// ─── knowledge_blocks 表 ─────────────────────────────────────────

/// 知识库内容块表（Block 领域实体）
///
/// 逻辑平铺存储：块按 sort 线性顺序，无物理父子。树关系由派生索引
/// block_tree_index 表达（标题区间/列表缩进推导，写入时物化，可重建）。
pub(crate) const CREATE_KNOWLEDGE_BLOCKS_TABLE: &str = r#"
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

pub(crate) const CREATE_KNOWLEDGE_BLOCKS_INDEXES: &[&str] = &[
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
pub(crate) const CREATE_BLOCK_TREE_INDEX_TABLE: &str = r#"
CREATE TABLE IF NOT EXISTS block_tree_index (
    block_id  TEXT PRIMARY KEY,
    doc_id    TEXT NOT NULL,
    parent_id TEXT,
    level     INTEGER NOT NULL DEFAULT 0,
    hpath     TEXT NOT NULL DEFAULT ''
);
"#;

pub(crate) const CREATE_BLOCK_TREE_INDEX_INDEXES: &[&str] =
    &["CREATE INDEX IF NOT EXISTS idx_tree_parent ON block_tree_index(parent_id);"];

/// 知识库全文搜索虚拟表
pub(crate) const CREATE_KNOWLEDGE_FTS_TABLE: &str = r#"
CREATE VIRTUAL TABLE IF NOT EXISTS knowledge_blocks_fts USING fts5(
    block_id, doc_id, content,
    tokenize='unicode61'
);
"#;

// ─── agents 表（主/子 Agent 当前状态）──────────────────────

/// 主/子 Agent 的当前身份、配置和生命周期。执行历史走消息历史；
/// 这里只保存最新状态。重启恢复：running 子 Agent → interrupted。
pub(crate) const CREATE_AGENTS_TABLE: &str = r#"
CREATE TABLE IF NOT EXISTS agents (
    id             TEXT PRIMARY KEY,
    origin_session TEXT NOT NULL,             -- 归属会话
    parent         TEXT NOT NULL,             -- 启动者 agent id；main 为空串
    kind           TEXT NOT NULL DEFAULT 'sub', -- main / sub
    name           TEXT NOT NULL DEFAULT '',  -- 主 agent 派发时给的名字（展示标签；空 = 无）
    summary        TEXT NOT NULL,             -- 任务摘要（列表展示）
    status         TEXT NOT NULL,             -- active / idle / hibernated / interrupted / released
    config         TEXT NOT NULL DEFAULT '{}',-- 当前 AgentConfig JSON
    outcome_summary TEXT,                     -- 落定摘要（结果尾部）
    started_at     TEXT NOT NULL,             -- ISO 8601
    updated_at     TEXT NOT NULL,             -- ISO 8601
    settled_at     TEXT                       -- ISO 8601
);
"#;

pub(crate) const CREATE_AGENTS_INDEXES: &[&str] =
    &["CREATE INDEX IF NOT EXISTS idx_agents_session ON agents(origin_session);"];
