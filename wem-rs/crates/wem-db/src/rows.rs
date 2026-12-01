//! 行类型：表里一行长什么样。定位列是普通字段，正文是 JSON——JSON 到领域对象的
//! 折叠在上层，这一层不知道 LedgerMessage、HistoryAction、AgentConfig 是什么。

// ─── 会话事实面 ──────────────────────────────────────────────────

/// agent_messages 的一行：正文是 LedgerMessage 的 JSON
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageRow {
    pub seq: i64,
    /// 写入时刻（ISO 8601）：回退点的标签用
    pub created_at: String,
    /// 写入时刻（UTC Unix 毫秒）：时间范围筛选与检索回报用
    pub created_at_ms: i64,
    pub payload: String,
}

/// agent_history_ops 的一行：正文是 HistoryAction 的 JSON，在自己的 at_seq 处生效
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryActionRow {
    pub seq: i64,
    pub at_seq: i64,
    pub payload: String,
}

/// agent_inputs 的一行：排队输入的 id 与 LedgerMessage 的 JSON
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputRow {
    pub id: String,
    pub payload: String,
}

/// sessions 索引行：列表专用，folder 是会话归属的权威（空串 = 全局会话）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRow {
    pub id: String,
    pub folder: String,
    pub title: String,
    pub message_count: i64,
    pub updated_at: String,
}

/// 文件夹聚合行：有归属目录的会话活动
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderRow {
    pub folder: String,
    pub session_count: i64,
    pub last_active: String,
}

/// agents 登记行：主/子 agent 的当前身份、配置（JSON）与生命周期
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRow {
    pub id: String,
    pub origin_session: String,
    pub parent: String,
    pub kind: String,
    pub name: String,
    pub summary: String,
    pub status: String,
    pub outcome_summary: Option<String>,
    pub started_at: String,
    pub settled_at: Option<String>,
}

/// background_tasks 登记行：后台命令的元数据（哑进程没有事件流，元数据行足够）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundTaskRow {
    pub id: String,
    pub origin_session: String,
    pub origin_agent: String,
    pub summary: String,
    pub status: String,
    pub started_at: String,
    pub settled_at: Option<String>,
    pub outcome_summary: Option<String>,
}

// ─── 知识索引 ────────────────────────────────────────────────────

/// 磁盘上一个文件的事实。扫描工作空间时和索引里记的比，都没变就不用打开包。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileFacts {
    pub mtime_ms: i64,
    pub size: u64,
}

/// 索引里记着的一篇文档。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocEntry {
    pub doc_id: String,
    pub path: String,
    pub title: String,
    pub entry_hash: String,
    pub mtime_ms: i64,
    pub size: u64,
}

/// 一篇文档索引出来的全部行。
#[derive(Debug, Clone, PartialEq)]
pub struct DocRows {
    pub doc_id: String,
    pub title: String,
    /// 正文规范形式的哈希。扫描工作空间时靠它判断一篇要不要重建索引。
    pub content_hash: String,
    pub blocks: Vec<BlockRow>,
    pub refs: Vec<RefRow>,
    /// 全文检索的条目，每个文本块一条。
    pub search: Vec<SearchRow>,
}

/// 一个块在树里的位置。正文不在这里，取内容要回到包里。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockRow {
    pub block_id: String,
    /// 父块的 ID，顶层块没有。
    pub parent_id: Option<String>,
    /// 阅读顺序，从 0 起，父块排在子块前面。
    pub df: u32,
    /// 祖先的层数，顶层块是 0。
    pub depth: u16,
    pub block_type: String,
    /// 属性，JSON 文本。
    pub props: String,
}

/// 一个块指向别的什么东西。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefRow {
    pub target: String,
    pub kind: RefKind,
    /// 发起引用的块。
    pub from: String,
}

/// 引用的目标是什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RefKind {
    Doc,
    Block,
    Asset,
}

impl RefKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Doc => "doc",
            Self::Block => "block",
            Self::Asset => "asset",
        }
    }
}

/// 一条全文检索的条目：哪个块，正文是什么。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchRow {
    pub block_id: String,
    pub body: String,
}

/// 一条反链：引用方的块，和它所在的文档。body 是引用方那一块的正文，界面直接拿它显示
/// 并把引用处标出来；引用方不是文本块时（比如一个 embed 块）是空串。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backlink {
    pub block_id: String,
    pub doc_id: String,
    pub doc_title: String,
    pub body: String,
}

/// 一条全文检索的命中：哪个块、在哪篇文档里、正文是什么。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHit {
    pub block_id: String,
    pub doc_id: String,
    pub body: String,
}
