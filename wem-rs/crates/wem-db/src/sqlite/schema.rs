//! 建表语句。会话与 agent 的表、知识索引的表各建各的，互不知道对方有哪些表。
//!
//! ## 会话库的表
//!
//! | 表 | 用途 |
//! |----|------|
//! | sessions / agent_messages | 会话：索引 + append-only 消息历史 |
//! | agents / background_tasks | Agent 当前状态与后台执行登记 |
//!
//! 会话模型：消息历史只保存消息与投影边界；配置和生命周期走当前状态表。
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
//! | sessions / agents → agent_messages / agent_history_ops / agent_inputs / background_tasks | session::delete_session_facts、agents::release_agent |
//!
//! 补约束的迁移（未做）：建带外键的新表 → 拷数据（顺带清孤儿行）→ 删旧表 →
//! 改名 → 重建索引，全程一个事务，由 PRAGMA user_version 判版本触发。

use rusqlite::{Connection, OptionalExtension};

use crate::DbInitError;

// ─── sessions 表（元数据索引，列表专用）────────────────────────

/// 会话索引行：标题/时间/消息数等列表元数据可从事件流重建，但 folder 列是例外——
/// 它记录会话归属，建行时定下就是权威，配置后来改了 working_dir 也不回填。
const CREATE_SESSIONS_TABLE: &str = r#"
CREATE TABLE IF NOT EXISTS sessions (
    id            TEXT PRIMARY KEY,                -- UUID v4
    folder     TEXT NOT NULL DEFAULT '',        -- 绑定的工作目录（空 = 全局 session）
    title         TEXT NOT NULL DEFAULT '',        -- 从首条 user 消息派生
    message_count INTEGER NOT NULL DEFAULT 0,     -- message 事件计数（列表显示用）
    created_at    TEXT NOT NULL,                  -- ISO 8601
    updated_at    TEXT NOT NULL                   -- ISO 8601
);
"#;

const CREATE_SESSIONS_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS idx_sessions_updated ON sessions(updated_at DESC);",
    "CREATE INDEX IF NOT EXISTS idx_sessions_folder ON sessions(folder);",
];

// ─── agent_messages 表（LedgerMessage 历史本体，只追加）────────────

/// 消息历史：append-only，seq 单调递增。
const CREATE_AGENT_MESSAGE_LOG_TABLE: &str = r#"
CREATE TABLE IF NOT EXISTS agent_messages (
    agent_id   TEXT NOT NULL,
    seq        INTEGER NOT NULL,               -- Agent 内单调递增
    type       TEXT NOT NULL,                  -- 消息种类（查询索引）
    payload    TEXT NOT NULL,                  -- JSON: 消息本体
    created_at TEXT NOT NULL,                  -- ISO 8601
    created_at_ms INTEGER NOT NULL DEFAULT 0,  -- UTC Unix 毫秒（筛选索引）
    PRIMARY KEY (agent_id, seq)
);
"#;

const CREATE_AGENT_MESSAGE_LOG_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS idx_agent_messages_type ON agent_messages(agent_id, type);",
    "CREATE INDEX IF NOT EXISTS idx_agent_messages_time ON agent_messages(agent_id, created_at_ms);",
];

// ─── agent_history_ops 表（辅助历史操作，不是消息）──────────────────

const CREATE_AGENT_HISTORY_OPS_TABLE: &str = r#"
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

const CREATE_AGENT_HISTORY_OPS_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS idx_agent_history_ops_at ON agent_history_ops(agent_id, at_seq, seq);",
];

// ─── agent_inputs 表（待处理输入，非对话历史）──────────────────

/// 忙时尚未进入对话的用户输入。领取后删除；进入对话时另写一条消息。
const CREATE_AGENT_INPUTS_TABLE: &str = r#"
CREATE TABLE IF NOT EXISTS agent_inputs (
    id         TEXT PRIMARY KEY,
    agent_id   TEXT NOT NULL,
    delivery   TEXT NOT NULL,
    message    TEXT NOT NULL,
    created_at TEXT NOT NULL
);
"#;

const CREATE_AGENT_INPUTS_INDEXES: &[&str] =
    &["CREATE INDEX IF NOT EXISTS idx_agent_inputs_agent ON agent_inputs(agent_id, created_at);"];

// ─── background_tasks 表（后台 bash 登记，编队登记的哑进程一类）──

/// 后台 bash 的元数据登记（无事件流——哑进程没有事件，元数据行足够）。
/// 智能后台单元（子 agent）不走本表：登记在 agents 表，执行存档走
/// agent_messages（键 = 子 agent id）。
/// 重启恢复：running 行 → interrupted（进程随旧 daemon 已死，kill_on_drop）
const CREATE_BACKGROUND_TASKS_TABLE: &str = r#"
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

const CREATE_BACKGROUND_TASKS_INDEXES: &[&str] = &[
    "CREATE INDEX IF NOT EXISTS idx_background_tasks_session ON background_tasks(origin_session);",
];

// ─── agents 表（主/子 agent 当前状态）──────────────────────

/// 主/子 agent 的当前身份、配置和生命周期。执行历史走消息历史；
/// 这里只保存最新状态。重启恢复：running 子 agent → interrupted。
const CREATE_AGENTS_TABLE: &str = r#"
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

const CREATE_AGENTS_INDEXES: &[&str] =
    &["CREATE INDEX IF NOT EXISTS idx_agents_session ON agents(origin_session);"];

/// 在一个连接上创建会话与 agent 的表和索引
pub(crate) fn create_session_schema(conn: &Connection) -> Result<(), DbInitError> {
    let apply = super::super::apply;
    apply(conn, "建 sessions 表", CREATE_SESSIONS_TABLE)?;
    for sql in CREATE_SESSIONS_INDEXES {
        apply(conn, "建 sessions 索引", sql)?;
    }
    apply(conn, "建 agent_messages 表", CREATE_AGENT_MESSAGE_LOG_TABLE)?;
    for sql in CREATE_AGENT_MESSAGE_LOG_INDEXES {
        apply(conn, "建 agent_messages 索引", sql)?;
    }
    apply(
        conn,
        "建 agent_history_ops 表",
        CREATE_AGENT_HISTORY_OPS_TABLE,
    )?;
    for sql in CREATE_AGENT_HISTORY_OPS_INDEXES {
        apply(conn, "建 agent_history_ops 索引", sql)?;
    }
    apply(conn, "建 agent_inputs 表", CREATE_AGENT_INPUTS_TABLE)?;
    for sql in CREATE_AGENT_INPUTS_INDEXES {
        apply(conn, "建 agent_inputs 索引", sql)?;
    }
    apply(
        conn,
        "建 background_tasks 表",
        CREATE_BACKGROUND_TASKS_TABLE,
    )?;
    for sql in CREATE_BACKGROUND_TASKS_INDEXES {
        apply(conn, "建 background_tasks 索引", sql)?;
    }
    apply(conn, "建 agents 表", CREATE_AGENTS_TABLE)?;
    for sql in CREATE_AGENTS_INDEXES {
        apply(conn, "建 agents 索引", sql)?;
    }
    Ok(())
}

// ─── 知识索引库的表 ───────────────────────────────────────────────
//
// 索引库里没有事实：每一行都能从工作空间里的文档包重新算出来。表结构变了就把
// 版本号加一，打开时发现版本对不上就清空重建，不做逐行的迁移。重建的代价是重新
// 扫一遍工作空间，换来的是永远不用再写迁移代码。
//
// 每个工作空间一份索引库，放在它自己的 .wem/index.sqlite 里，不和会话的表共库。

/// 索引表结构的版本。改了下面的建表语句就加一。
const KNOWLEDGE_SCHEMA_VERSION: u32 = 3;

/// 版本号存在 index_meta 表里用的键。
const VERSION_KEY: &str = "schema_version";

/// 工作空间里的每一篇文档一行：包在哪个文件里，正文变没变。
const CREATE_DOCS: &str = r#"
CREATE TABLE IF NOT EXISTS index_docs (
    doc_id      TEXT PRIMARY KEY,
    path        TEXT NOT NULL,
    title       TEXT NOT NULL DEFAULT '',
    entry_hash  TEXT NOT NULL,
    mtime_ms    INTEGER NOT NULL,
    size        INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_index_docs_path ON index_docs(path);
"#;

/// 每个块一行：包在哪、树在哪、排在第几。正文不在这里，取内容回到包里。
const CREATE_BLOCKS: &str = r#"
CREATE TABLE IF NOT EXISTS index_blocks (
    block_id   TEXT PRIMARY KEY,
    doc_id     TEXT NOT NULL,
    parent_id  TEXT,
    df         INTEGER NOT NULL,
    depth      INTEGER NOT NULL,
    block_type TEXT NOT NULL,
    props      TEXT NOT NULL DEFAULT '{}'
);
CREATE INDEX IF NOT EXISTS idx_index_blocks_doc_df ON index_blocks(doc_id, df);
CREATE INDEX IF NOT EXISTS idx_index_blocks_parent ON index_blocks(parent_id);
"#;

/// 谁引用了谁。doc_id 是发起引用的那个块所在的文档，删一篇时连引用一起删。
const CREATE_REFS: &str = r#"
CREATE TABLE IF NOT EXISTS index_refs (
    target_id  TEXT NOT NULL,
    kind       TEXT NOT NULL,
    from_block TEXT NOT NULL,
    doc_id     TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_index_refs_target ON index_refs(target_id, kind);
CREATE INDEX IF NOT EXISTS idx_index_refs_doc ON index_refs(doc_id);
"#;

/// 全文检索。block_id 和 doc_id 只是定位，不参与索引，否则按词搜会命中 ID。
/// unicode61 不会切开连续的汉字，所以中文靠子串匹配兜底，在存储层的搜索里。
const CREATE_FTS: &str = r#"
CREATE VIRTUAL TABLE IF NOT EXISTS index_fts USING fts5(
    block_id UNINDEXED, doc_id UNINDEXED, body,
    tokenize='unicode61'
);
"#;

const CREATE_META: &str =
    "CREATE TABLE IF NOT EXISTS index_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);";

/// 建表，并对版本号：对不上就把这几张表删掉按新结构重建。
///
/// 只清表不清库：删变了之后 CREATE TABLE IF NOT EXISTS 不会动旧表，后面按新列
/// 插入就会失败。索引表全是派生的，删了能从包里重建，所以不做迁移。
pub(crate) fn ensure_knowledge_schema(conn: &Connection) -> Result<(), DbInitError> {
    let apply = super::super::apply;
    // 先只建版本表：别的表可能还是旧结构，照着新结构给旧表建索引会失败，等看过版本再说
    apply(conn, "建 index_meta 表", CREATE_META)?;
    let stored: Option<String> = conn
        .query_row(
            "SELECT value FROM index_meta WHERE key = ?1",
            [VERSION_KEY],
            |row| row.get(0),
        )
        .optional()
        .map_err(|source| DbInitError::Schema {
            what: "读索引表结构的版本",
            source,
        })?;
    if stored.as_deref() == Some(KNOWLEDGE_SCHEMA_VERSION.to_string().as_str()) {
        return Ok(());
    }
    // 没有版本号是第一次打开，有而不对是旧结构：两种情况都把表整个换掉——
    // 刚建的空表删了再建一遍无妨，换来的是不用分辨这张表是按哪个结构建的
    drop_tables(conn).map_err(|source| DbInitError::Schema {
        what: "删掉旧表结构的索引表",
        source,
    })?;
    create_knowledge_tables(conn)?;
    conn.execute(
        "INSERT INTO index_meta (key, value) VALUES (?1, ?2)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [
            VERSION_KEY.to_string(),
            KNOWLEDGE_SCHEMA_VERSION.to_string(),
        ],
    )
    .map_err(|source| DbInitError::Schema {
        what: "写索引表结构的版本",
        source,
    })?;
    Ok(())
}

fn drop_tables(conn: &Connection) -> rusqlite::Result<()> {
    for table in [
        "index_fts",
        "index_docs",
        "index_blocks",
        "index_refs",
        "index_meta",
    ] {
        conn.execute_batch(&format!("DROP TABLE IF EXISTS {table};"))?;
    }
    Ok(())
}

fn create_knowledge_tables(conn: &Connection) -> Result<(), DbInitError> {
    let apply = super::super::apply;
    for (what, sql) in [
        ("建 index_docs 表", CREATE_DOCS),
        ("建 index_blocks 表", CREATE_BLOCKS),
        ("建 index_refs 表", CREATE_REFS),
        ("建 index_fts 表", CREATE_FTS),
        ("建 index_meta 表", CREATE_META),
    ] {
        apply(conn, what, sql)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::open_memory_knowledge_index;

    #[test]
    fn knowledge_tables_exist_and_the_version_is_recorded() {
        let db = open_memory_knowledge_index();
        db.with_connection(|conn| {
            for table in [
                "index_docs",
                "index_blocks",
                "index_refs",
                "index_fts",
                "index_meta",
            ] {
                // 查 sqlite_master 只会因为 SQL 写错而失败
                let exists: bool = conn
                    .query_row(
                        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = ?1)",
                        [table],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert!(exists, "缺少表: {table}");
            }
            let version: String = conn
                .query_row(
                    "SELECT value FROM index_meta WHERE key = 'schema_version'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(version, KNOWLEDGE_SCHEMA_VERSION.to_string());
        });
    }

    #[test]
    fn an_older_knowledge_version_is_wiped_and_rebuilt() {
        let db = open_memory_knowledge_index();
        db.with_connection(|conn| {
            conn.execute(
                "INSERT INTO index_docs VALUES ('d1', 'a.wemd', '', 'h', 0, 0)",
                [],
            )
            .unwrap();
            // 假装这些行是按更早的表结构写进去的
            conn.execute("UPDATE index_meta SET value = '0'", [])
                .unwrap();
        });
        db.with_connection(|conn| {
            ensure_knowledge_schema(conn).unwrap();
            let left: i64 = conn
                .query_row("SELECT COUNT(*) FROM index_docs", [], |row| row.get(0))
                .unwrap();
            assert_eq!(left, 0, "旧结构的行应被清空");
        });
    }

    /// 列变了之后 CREATE TABLE IF NOT EXISTS 不会动旧表，所以版本对不上要删表重建
    #[test]
    fn an_older_knowledge_schema_is_rebuilt_with_every_column() {
        // 什么表都没有的裸内存库：先按上一版结构建表，再让 ensure 发现版本对不上
        let db = crate::SqliteDb::new(
            rusqlite::Connection::open_in_memory().expect("内存数据库创建失败"),
        );
        db.with_connection(|conn| {
            // 假装是上一版：blocks 表少一列，版本号也是旧的
            conn.execute_batch(
                "CREATE TABLE index_blocks (block_id TEXT PRIMARY KEY, doc_id TEXT NOT NULL);
                 CREATE TABLE index_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
                 INSERT INTO index_meta VALUES ('schema_version', '1');",
            )
            .unwrap();
        });
        db.with_connection(|conn| {
            ensure_knowledge_schema(conn).unwrap();
            let columns: Vec<String> = conn
                .prepare("SELECT name FROM pragma_table_info('index_blocks') ORDER BY cid")
                .unwrap()
                .query_map([], |row| row.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            assert!(
                columns.contains(&"depth".to_string()),
                "重建后每一列都要在: {columns:?}"
            );
        });
    }
}
