//! SQLite Schema 定义：会话与 agent 的表。
//!
//! 建表 DDL 与索引集中在这里。连接和 PRAGMA 在 wem-db，由 repo/init.rs 拿到连接后执行。
//! 知识库的表在 wem-knowledge 自己的 schema 里，两边互不知道对方有哪些表。
//!
//! ## 表结构（Session 会话模型）
//!
//! | 表 | 用途 |
//! |----|------|
//! | sessions / agent_messages | 会话：索引 + append-only 消息历史 |
//! | agents / background_tasks | Agent 当前状态与后台执行登记 |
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
//! | sessions / agents → agent_messages / agent_history_ops / agent_inputs / background_tasks | repo/session_repo/purge.rs 的 delete_session_facts、repo/agent_repo.rs 的 release_agent |
//!
//! 补约束的迁移（未做）：建带外键的新表 → 拷数据（顺带清孤儿行）→ 删旧表 →
//! 改名 → 重建索引，全程一个事务，由 PRAGMA user_version 判版本触发——这套版本
//! 控制机制在 repo/init.rs 里还没有。

// ─── sessions 表（元数据索引，列表专用）────────────────────────

/// 会话索引行：标题/时间/消息数等列表元数据可从事件流重建，但 folder 列是例外——
/// 它记录会话归属，建行时定下就是权威，配置后来改了 working_dir 也不回填。
pub(crate) const CREATE_SESSIONS_TABLE: &str = r#"
CREATE TABLE IF NOT EXISTS sessions (
    id            TEXT PRIMARY KEY,                -- UUID v4
    folder     TEXT NOT NULL DEFAULT '',        -- 绑定的工作目录（空 = 全局 session）
    title         TEXT NOT NULL DEFAULT '',        -- 从首条 user 消息派生
    message_count INTEGER NOT NULL DEFAULT 0,     -- message 事件计数（列表显示用）
    created_at    TEXT NOT NULL,                  -- ISO 8601
    updated_at    TEXT NOT NULL                   -- ISO 8601
);
"#;

pub(crate) const CREATE_SESSIONS_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS idx_sessions_updated ON sessions(updated_at DESC);",
    "CREATE INDEX IF NOT EXISTS idx_sessions_folder ON sessions(folder);",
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
