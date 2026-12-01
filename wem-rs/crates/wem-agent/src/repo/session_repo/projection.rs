//! 读投影不变量
//!
//! 磁盘上的消息日志与历史操作只追加不改写；当前有效的对话、界面历史、回退点、
//! 会话列表都是从这里现算出来的投影。投影一行都不写；读失败交回调用方，不
//! 拿空视图顶替——「读不出来」和「本来就没有历史」是两件事，界面按前者报错、
//! 按后者显示空会话。
//!
//! 各视图共用同一条重放规则：消息按 seq 升序，操作在自己的 at_seq 处生效。
//! 压缩让旧摘要消隐、清空清掉全部、回退把视图截到目标处，但磁盘行一条都不删
//! ——回退之后还要能往回看。

use rusqlite::{Connection, params};

use crate::agent::sessions::{RewindPoint, RewindPointKind};
use wem_provider::ContentBlock;

use crate::agent::ledger::{LedgerMessage, MessageKind};
use crate::agent::sessions::history::{HistoryAction, HistoryActionRow, HistoryEntry, HistoryPage};
use crate::agent::sessions::types::SessionSummary;

/// 一条持久化的 LedgerMessage 及其存储位置。
#[derive(Clone)]
pub struct MessageRow {
    pub seq: i64,
    /// 写入时刻（ISO 8601）：回退点的标签用
    pub created_at: String,
    /// 写入时刻（UTC Unix 毫秒）：时间范围筛选与检索回报用
    pub created_at_ms: i64,
    pub message: LedgerMessage,
}

// ─── 日志读取 ────────────────────────────────────────────────────

/// 读全部 LedgerMessage（按 seq 升序；坏行容错跳过）
pub fn load_messages(
    conn: &Connection,
    agent_id: &str,
) -> Result<Vec<MessageRow>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT seq, created_at, created_at_ms, payload FROM agent_messages
         WHERE agent_id = ?1 ORDER BY seq",
    )?;
    let rows = stmt.query_map(params![agent_id], message_columns)?;
    let mut out = Vec::new();
    for row in rows {
        if let Some(message) = message_row(row?) {
            out.push(message);
        }
    }
    Ok(out)
}

/// 最近 limit 条带工具块的消息（assistant 的 tool_use、tool_result 的结果），新的在前。
/// 事件补发按调用 id 回账本取正文时用：能被补发的调用都在事件环里，只读环够得着
/// 的这一段，更早的历史不必整份读进来
pub fn load_recent_tool_calls(
    conn: &Connection,
    agent_id: &str,
    limit: usize,
) -> Result<Vec<MessageRow>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT seq, created_at, created_at_ms, payload FROM agent_messages
         WHERE agent_id = ?1 AND type IN ('assistant', 'tool_result')
         ORDER BY seq DESC LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![agent_id, limit as i64], message_columns)?;
    let mut out = Vec::new();
    for row in rows {
        if let Some(message) = message_row(row?) {
            out.push(message);
        }
    }
    Ok(out)
}

fn message_columns(row: &rusqlite::Row<'_>) -> rusqlite::Result<(i64, String, i64, String)> {
    Ok((
        row.get::<_, i64>(0)?,
        row.get::<_, String>(1)?,
        row.get::<_, i64>(2)?,
        row.get::<_, String>(3)?,
    ))
}

/// 一行 → 一条消息。损坏行要告警：静默跳过会留下孤儿 tool_use（协议 400）且无从排查
fn message_row(
    (seq, created_at, created_at_ms, payload): (i64, String, i64, String),
) -> Option<MessageRow> {
    match serde_json::from_str::<LedgerMessage>(&payload) {
        Ok(message) => Some(MessageRow {
            seq,
            created_at,
            created_at_ms,
            message,
        }),
        Err(e) => {
            tracing::warn!(seq, error = %e, "session LedgerMessage 反序列化失败，已跳过（旧数据或损坏行）");
            None
        }
    }
}

pub fn load_actions(
    conn: &Connection,
    agent_id: &str,
) -> Result<Vec<HistoryActionRow>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT seq, at_seq, payload FROM agent_history_ops
          WHERE agent_id = ?1 ORDER BY at_seq, seq",
    )?;
    let rows = stmt.query_map(params![agent_id], |row| {
        Ok((
            row.get::<_, i64>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (seq, at_seq, payload) = row?;
        match serde_json::from_str::<HistoryAction>(&payload) {
            Ok(action) => out.push(HistoryActionRow {
                seq,
                at_seq,
                action,
            }),
            Err(error) => tracing::warn!(seq, %error, "历史操作反序列化失败，已跳过"),
        }
    }
    Ok(out)
}

// ─── 序号与存在性 ────────────────────────────────────────────────

/// 消息历史是否存在——索引行缺失但消息在的孤儿会话恢复用。
/// 读失败返回 Err：调用方据此拒绝装载或拒绝销毁，不把「读不出来」当成「没有」。
pub fn has_messages(conn: &Connection, agent_id: &str) -> Result<bool, rusqlite::Error> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_messages WHERE agent_id = ?1)",
        [agent_id],
        |row| row.get::<_, bool>(0),
    )
}

/// 最大的消息序号（rewind 边界校验用）。没有消息是 None 而非 0——seq 0 就是
/// 第一条消息，冒充 0 分不开「还没有事件」和「有一条事件」。读失败返回 Err。
pub fn max_seq(conn: &Connection, agent_id: &str) -> Result<Option<i64>, rusqlite::Error> {
    conn.query_row(
        "SELECT MAX(seq) FROM agent_messages WHERE agent_id = ?1",
        [agent_id],
        |row| row.get::<_, Option<i64>>(0),
    )
}

/// 索引行是否存在（= 会话在列表里有条目）
pub fn exists(conn: &Connection, session_id: &str) -> Result<bool, rusqlite::Error> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sessions WHERE id = ?1)",
        params![session_id],
        |row| row.get(0),
    )
}

/// 判断 restore intent 对应的回退边界是否已经提交。恢复意向记录了操作前
/// 的最大 seq，用它排除历史上同 target_seq 的旧回退。
pub fn rewind_committed_after(
    conn: &Connection,
    agent_id: &str,
    target_seq: i64,
    before_seq: i64,
) -> Result<bool, rusqlite::Error> {
    let mut stmt =
        conn.prepare("SELECT payload FROM agent_history_ops WHERE agent_id = ?1 AND at_seq >= ?2")?;
    let payloads = stmt.query_map(params![agent_id, before_seq], |row| row.get::<_, String>(0))?;
    for payload in payloads {
        let Ok(action) = serde_json::from_str::<HistoryAction>(&payload?) else {
            continue;
        };
        if matches!(
            action,
            HistoryAction::Rewind {
                target_seq: event_seq,
                ..
            } if event_seq == target_seq
        ) {
            return Ok(true);
        }
    }
    Ok(false)
}

// ─── 重放：有效视图（模型上下文）────────────────────────────────

/// 折叠派生消息视图（全会话视角）：按 seq 顺序应用 LedgerMessage / 压缩边界 /
/// 清空边界 / 对话回退，得到「当前有效」的消息窗口。tool 配对不变量由
/// 写入侧保证（boundary 只落在配对完整边界）。重放产物喂给 ContextManager。
pub fn effective_messages(
    conn: &Connection,
    agent_id: &str,
) -> Result<Vec<LedgerMessage>, rusqlite::Error> {
    let rows = load_messages(conn, agent_id)?;
    let actions = load_actions(conn, agent_id)?;
    Ok(fold_messages(&rows, &actions))
}

/// 截至某序号（含）的折叠派生——rewind 边界校验用（回退后的模型视角先算
/// 一遍，检查工具配对是否完整再落账）
pub fn effective_messages_up_to(
    conn: &Connection,
    agent_id: &str,
    up_to_seq: i64,
) -> Result<Vec<LedgerMessage>, rusqlite::Error> {
    let mut rows = load_messages(conn, agent_id)?;
    rows.retain(|row| row.seq <= up_to_seq);
    let actions = load_actions(conn, agent_id)?
        .into_iter()
        .filter(|action| action.at_seq <= up_to_seq)
        .collect::<Vec<_>>();
    Ok(fold_messages(&rows, &actions))
}

/// 折叠 LedgerMessage 列表为「当前有效消息视图」。
fn fold_messages(rows: &[MessageRow], actions: &[HistoryActionRow]) -> Vec<LedgerMessage> {
    fold_entries(rows, actions)
        .into_iter()
        .map(|(_, message)| message)
        .collect()
}

/// 折叠成有效视图，条目带 seq：压缩要按 seq 判边界，不能靠条数数——
/// 回退（rewind）过的会话里，行还在账本上但已经不在视图里，数条数会把它们算回来。
///
/// 写入路径也用它（append.rs 的压缩边界换算），所以对兄弟模块可见。
pub(super) fn fold_entries(
    rows: &[MessageRow],
    actions: &[HistoryActionRow],
) -> Vec<(i64, LedgerMessage)> {
    let summaries = rows
        .iter()
        .filter(|row| row.message.kind() == MessageKind::Compact)
        .map(|row| (row.seq, row.message.clone()))
        .collect::<std::collections::HashMap<_, _>>();
    let mut out: Vec<(i64, LedgerMessage)> = Vec::new();
    let mut action_idx = 0;
    let first_seq = rows.first().map_or(i64::MAX, |row| row.seq);
    while action_idx < actions.len() && actions[action_idx].at_seq < first_seq {
        apply_action_to_view(&mut out, rows, actions, action_idx, &summaries);
        action_idx += 1;
    }
    for row in rows {
        if row.message.kind() != MessageKind::Environment
            && row.message.kind() != MessageKind::Compact
        {
            out.push((row.seq, row.message.clone()));
        }
        while action_idx < actions.len() && actions[action_idx].at_seq == row.seq {
            apply_action_to_view(&mut out, rows, actions, action_idx, &summaries);
            action_idx += 1;
        }
    }
    while action_idx < actions.len() {
        apply_action_to_view(&mut out, rows, actions, action_idx, &summaries);
        action_idx += 1;
    }
    out
}

fn apply_action_to_view(
    out: &mut Vec<(i64, LedgerMessage)>,
    rows: &[MessageRow],
    actions: &[HistoryActionRow],
    action_idx: usize,
    summaries: &std::collections::HashMap<i64, LedgerMessage>,
) {
    match &actions[action_idx].action {
        HistoryAction::Compact {
            summary_seq,
            replaced_through_seq,
        } => {
            let Some(summary) = summaries.get(summary_seq) else {
                return;
            };
            // 上下文 = 压缩消息 + 边界之后的消息。旧压缩消息的 seq 在日志
            // 尾部、位置却在视图头——按 seq 过滤永远删不掉它（尾部很小被
            // 整段换掉时会复活），取代范围按视图位置解释：旧压缩消息随
            // 下一次压缩一律消隐
            out.retain(|(seq, message)| {
                message.kind() != MessageKind::Compact && seq > replaced_through_seq
            });
            out.insert(0, (*summary_seq, summary.clone()));
        }
        HistoryAction::Clear => out.clear(),
        HistoryAction::Rewind { target_seq, .. } => {
            let Some(row_idx) = rows.iter().position(|row| row.seq == *target_seq) else {
                out.clear();
                return;
            };
            let scoped = actions[..action_idx]
                .iter()
                .filter(|action| action.at_seq <= *target_seq)
                .cloned()
                .collect::<Vec<_>>();
            *out = fold_entries(&rows[..=row_idx], &scoped);
        }
        HistoryAction::RunEnded { .. } => {}
    }
}

// ─── 重放：展示视图（界面时间线）────────────────────────────────

/// 客户端时间线：应用清空与回退边界，保留压缩边界和原始消息序号。
pub fn timeline_rows(
    conn: &Connection,
    agent_id: &str,
) -> Result<Vec<MessageRow>, rusqlite::Error> {
    let rows = load_messages(conn, agent_id)?;
    let actions = load_actions(conn, agent_id)?;
    Ok(display_message_rows(&rows, &actions))
}

/// 展示视图：保留原始 LedgerMessage，但应用清空与回退边界；压缩只影响模型视图。
fn display_message_rows(rows: &[MessageRow], actions: &[HistoryActionRow]) -> Vec<MessageRow> {
    display_rows(rows, actions).into_iter().cloned().collect()
}

fn display_rows<'a>(rows: &'a [MessageRow], actions: &[HistoryActionRow]) -> Vec<&'a MessageRow> {
    let mut out: Vec<&MessageRow> = Vec::new();
    let mut action_idx = 0;
    let first_seq = rows.first().map_or(i64::MAX, |row| row.seq);
    while action_idx < actions.len() && actions[action_idx].at_seq < first_seq {
        apply_action_to_display(&mut out, &actions[action_idx]);
        action_idx += 1;
    }
    for row in rows {
        if row.message.kind() != MessageKind::Environment
            && row.message.kind() != MessageKind::Compact
        {
            out.push(row);
        }
        while action_idx < actions.len() && actions[action_idx].at_seq == row.seq {
            apply_action_to_display(&mut out, &actions[action_idx]);
            action_idx += 1;
        }
    }
    while action_idx < actions.len() {
        apply_action_to_display(&mut out, &actions[action_idx]);
        action_idx += 1;
    }
    out
}

fn apply_action_to_display(out: &mut Vec<&MessageRow>, action: &HistoryActionRow) {
    match &action.action {
        HistoryAction::Clear => out.clear(),
        HistoryAction::Rewind { target_seq, .. } => {
            out.truncate(
                out.iter()
                    .position(|row| row.seq == *target_seq)
                    .map_or(0, |index| index + 1),
            );
        }
        HistoryAction::Compact { .. } | HistoryAction::RunEnded { .. } => {}
    }
}

// ─── 界面历史分页 ────────────────────────────────────────────────

/// UI 历史分页：保留原始消息和压缩/清空/回退/RunEnded 边界。
/// cursor 为空时取最新一页；返回的 next_cursor 用于继续向前翻旧记录。
/// 读失败返回 Err——空页与读失败在结果上不是一回事。
pub fn history_page(
    conn: &Connection,
    agent_id: &str,
    cursor: Option<&str>,
    limit: usize,
) -> Result<HistoryPage, rusqlite::Error> {
    let rows = load_messages(conn, agent_id)?;
    let actions = load_actions(conn, agent_id)?;
    let summaries = rows
        .iter()
        .filter(|row| row.message.kind() == MessageKind::Compact)
        .map(|row| (row.seq, row.message.clone()))
        .collect::<std::collections::HashMap<_, _>>();
    let mut entries = Vec::new();
    let first_seq = rows.first().map_or(i64::MAX, |row| row.seq);
    let mut action_idx = 0;
    while action_idx < actions.len() && actions[action_idx].at_seq < first_seq {
        apply_action_to_entries(&mut entries, &actions[action_idx], &summaries);
        action_idx += 1;
    }
    for row in rows {
        if row.message.kind() != MessageKind::Environment
            && row.message.kind() != MessageKind::Compact
        {
            entries.push(HistoryEntry::Message {
                seq: row.seq,
                message: row.message,
            });
        }
        while action_idx < actions.len() && actions[action_idx].at_seq == row.seq {
            apply_action_to_entries(&mut entries, &actions[action_idx], &summaries);
            action_idx += 1;
        }
    }
    while action_idx < actions.len() {
        apply_action_to_entries(&mut entries, &actions[action_idx], &summaries);
        action_idx += 1;
    }

    let limit = limit.max(1);
    let end = cursor
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(entries.len())
        .min(entries.len());
    // 分页预算按「消息条数」算，不按条目：run_ended / 压缩边界这类标记只是
    // 夹在消息之间的装饰。按条目数分页时，标记密集的尾部会把整页占满——
    // 客户端拿到「最新一页」里一条消息都没有，界面当成空会话（实拍：进入
    // 会话显示欢迎卡，往回滚才出历史）
    let mut start = end;
    let mut messages = 0usize;
    while start > 0 && messages < limit {
        start -= 1;
        if is_message_entry(&entries[start]) {
            messages += 1;
        }
    }
    // 分页边界不能切开「工具调用 + 其结果」：翻页交界处若把结果单独带过来，
    // 前插后就是一张没有调用的孤立结果卡。向前让位到调用处（宁可多带几条）
    while start > 0 && is_tool_result_entry(&entries[start]) {
        start -= 1;
    }
    let page = entries[start..end].to_vec();
    Ok(HistoryPage {
        entries: page,
        next_cursor: (start > 0).then(|| start.to_string()),
    })
}

/// 该条目是否是工具结果（分页边界让位用：结果必须跟它的调用同页）
fn is_message_entry(entry: &HistoryEntry) -> bool {
    matches!(entry, HistoryEntry::Message { .. })
}

fn is_tool_result_entry(entry: &HistoryEntry) -> bool {
    let HistoryEntry::Message { message, .. } = entry else {
        return false;
    };
    message.kind() == MessageKind::ToolResult
}

fn apply_action_to_entries(
    entries: &mut Vec<HistoryEntry>,
    row: &HistoryActionRow,
    summaries: &std::collections::HashMap<i64, LedgerMessage>,
) {
    match &row.action {
        HistoryAction::Compact {
            summary_seq,
            replaced_through_seq,
        } => {
            if let Some(summary) = summaries.get(summary_seq) {
                // 压缩只影响模型视图：界面历史保留全部原始消息，只在这里打一个标记
                // （用户要能回看压缩之前的完整对话）
                entries.push(HistoryEntry::CompactBoundary {
                    seq: row.seq,
                    summary_preview: summary
                        .text_content()
                        .map(|text| crate::text::truncate_chars(text.trim(), 240))
                        .unwrap_or_default(),
                    replaced_through_seq: *replaced_through_seq,
                });
            }
        }
        HistoryAction::Clear => {
            entries.clear();
            entries.push(HistoryEntry::Cleared { seq: row.seq });
        }
        HistoryAction::Rewind {
            target_seq, reason, ..
        } => {
            let keep = entries
                .iter()
                .position(|entry| history_entry_seq(entry) == *target_seq)
                .map(|index| index + 1)
                .unwrap_or(0);
            entries.truncate(keep);
            entries.push(HistoryEntry::Rewound {
                seq: row.seq,
                target_seq: *target_seq,
                reason: reason.clone(),
            });
        }
        HistoryAction::RunEnded { run } => {
            entries.push(HistoryEntry::RunEnded {
                seq: row.seq,
                run: run.clone(),
            });
        }
    }
}

fn history_entry_seq(entry: &HistoryEntry) -> i64 {
    match entry {
        HistoryEntry::Message { seq, .. }
        | HistoryEntry::CompactBoundary { seq, .. }
        | HistoryEntry::Cleared { seq }
        | HistoryEntry::Rewound { seq, .. }
        | HistoryEntry::RunEnded { seq, .. } => *seq,
    }
}

// ─── 回退点 ──────────────────────────────────────────────────────

/// 回退目标是否仍在当前展示视图里。已被 earlier Rewound 遮蔽的事件不能再作为
/// 新目标，否则会把已经放弃的路径复活。
///
/// 读失败返回 Err：界面要能报「读不到历史」，而不是显示「回退点不可用」。
pub fn rewind_target_visible(
    conn: &Connection,
    agent_id: &str,
    target_seq: i64,
) -> Result<bool, rusqlite::Error> {
    let rows = load_messages(conn, agent_id)?;
    let actions = load_actions(conn, agent_id)?;
    Ok(display_rows(&rows, &actions)
        .iter()
        .any(|row| row.seq == target_seq))
}

/// 列出当前有效历史里的安全回退点。只把用户可理解的边界交给客户端；
/// 排队输入、任务边界与压缩事件仍留在内核轨迹里。
/// 内核内部使用的回退候选：协议读模型加上当前线性存储的边界序号。
#[derive(Clone)]
pub struct RewindCandidate {
    pub point: RewindPoint,
    pub target_seq: i64,
}

/// /rewind 是选择器，不是历史导出。只保留最近一段可选项，避免大会话把
/// 数万条边界和无界响应一起塞给客户端。
const REWIND_POINT_LIMIT: usize = 200;

#[derive(Default)]
struct ToolPairCursor {
    uses: std::collections::HashSet<String>,
    results: std::collections::HashSet<String>,
}

impl ToolPairCursor {
    fn observe(&mut self, message: &LedgerMessage) {
        for block in message.content() {
            match block {
                ContentBlock::ToolUse { id, .. } => {
                    if !self.results.remove(id) {
                        self.uses.insert(id.clone());
                    }
                }
                ContentBlock::ToolResult { tool_use_id, .. } => {
                    // 与已出现的 tool_use 配上对就消掉它；否则先记下这个孤立结果
                    let paired = self.uses.remove(tool_use_id);
                    if !paired {
                        self.results.insert(tool_use_id.clone());
                    }
                }
                _ => {}
            }
        }
    }

    fn complete(&self) -> bool {
        self.uses.is_empty() && self.results.is_empty()
    }
}

/// 读失败返回 Err：选择器为空与读不出来不是一回事（见本模块头注释）。
pub fn rewind_candidates(
    conn: &Connection,
    agent_id: &str,
) -> Result<Vec<RewindCandidate>, rusqlite::Error> {
    let rows = load_messages(conn, agent_id)?;
    let actions = load_actions(conn, agent_id)?;
    let mut pairs = ToolPairCursor::default();
    let mut out = std::collections::VecDeque::with_capacity(REWIND_POINT_LIMIT);
    for row in display_rows(&rows, &actions) {
        pairs.observe(&row.message);
        let message = &row.message;
        if !matches!(message.kind(), MessageKind::User | MessageKind::Assistant) {
            continue;
        }
        if !pairs.complete() {
            continue;
        }
        let prefix = if message.kind() == MessageKind::User {
            "用户"
        } else {
            "助手"
        };
        let preview = message.text_content().unwrap_or("（无文本预览）").trim();
        let target_seq = row.seq;
        let point = RewindPoint {
            id: format!("seq-{target_seq}"),
            kind: if message.kind() == MessageKind::User {
                RewindPointKind::UserMessage
            } else {
                RewindPointKind::AssistantMessage
            },
            created_at: row.created_at.clone(),
            label: format!("{prefix}：{}", crate::text::truncate_chars(preview, 80)),
            snapshot_point: None,
            files: Vec::new(),
        };
        out.push_back(RewindCandidate { point, target_seq });
        if out.len() > REWIND_POINT_LIMIT {
            out.pop_front();
        }
    }
    Ok(out.into_iter().collect())
}

/// 工具调用与结果的配对完整性：截断后的消息里每个 ToolUse 都有对应的
/// ToolResult，反之亦然。rewind 边界校验用——拆散配对会导致
/// Anthropic/DeepSeek 端点 400
pub(crate) fn tool_pairs_complete(messages: &[LedgerMessage]) -> bool {
    use std::collections::HashSet;
    let mut uses: HashSet<&str> = HashSet::new();
    let mut results: HashSet<&str> = HashSet::new();
    for m in messages {
        for b in m.content() {
            match b {
                ContentBlock::ToolUse { id, .. } => {
                    uses.insert(id.as_str());
                }
                ContentBlock::ToolResult { tool_use_id, .. } => {
                    results.insert(tool_use_id.as_str());
                }
                _ => {}
            }
        }
    }
    uses == results
}

// ─── 会话列表 ────────────────────────────────────────────────────

/// 会话归属的权威读点：sessions.folder（空串 = 全局会话）。
///
/// 索引行就是归属本身，装载时不能拿当前配置的 working_dir 重算——改配置里的
/// working_dir 不算改会话归属（那一行是建行时定下的，见
/// Session::derive_folder 与 recovery.rs 的 ensure_session_row）。
///
/// 行不存在返回 Err(QueryReturnedNoRows)：装载路径上那说明建行失败，
/// 调用方据此回退到配置推导，而不是把会话当成全局会话。
pub fn session_folder(
    conn: &Connection,
    session_id: &str,
) -> Result<Option<String>, rusqlite::Error> {
    let folder: String = conn.query_row(
        "SELECT folder FROM sessions WHERE id = ?1",
        params![session_id],
        |row| row.get(0),
    )?;
    Ok((!folder.is_empty()).then_some(folder))
}

/// 列出会话摘要（按 updated_at DESC；folder 过滤：None=全部）
pub fn list_session_summaries(
    conn: &Connection,
    folder: Option<&str>,
) -> Result<Vec<SessionSummary>, rusqlite::Error> {
    let map_row = |row: &rusqlite::Row| -> rusqlite::Result<SessionSummary> {
        let ws: String = row.get(1)?;
        Ok(SessionSummary {
            id: row.get(0)?,
            folder: if ws.is_empty() { None } else { Some(ws) },
            title: row.get(2)?,
            message_count: row.get::<_, i64>(3)? as u64,
            updated_at: row.get(4)?,
        })
    };
    const SELECT: &str = "SELECT id, folder, title, message_count, updated_at FROM sessions";
    match folder {
        Some(w) => {
            let sql = format!("{SELECT} WHERE folder = ?1 ORDER BY updated_at DESC");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([w], map_row)?;
            rows.collect()
        }
        None => {
            let sql = format!("{SELECT} ORDER BY updated_at DESC");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], map_row)?;
            rows.collect()
        }
    }
}

/// 文件夹聚合（folders.list）：distinct folder + 会话数 + 最近活跃，按活跃倒序。
/// 全局会话（folder 为空串）不参与——文件夹 = 有归属目录的会话活动。
pub fn list_folders(
    conn: &Connection,
) -> Result<Vec<crate::agent::sessions::FolderSummary>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT folder, COUNT(*), MAX(updated_at) FROM sessions \
         WHERE folder != '' GROUP BY folder ORDER BY MAX(updated_at) DESC",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(crate::agent::sessions::FolderSummary {
            folder: row.get(0)?,
            session_count: row.get::<_, i64>(1)? as u64,
            last_active: row.get(2)?,
        })
    })?;
    rows.collect()
}

#[cfg(test)]
mod tests {
    // 走 append 模块本身而不是 session_repo 的同名转出：session_repo::append
    // 既是模块名又是函数名，从父模块导入会在两个命名空间里撞车
    use super::super::append::{append, write_history};
    use super::*;
    use crate::agent::ledger::HistoryWrite;
    use crate::agent::ledger::MessageSender;

    /// 回退动作写下的装饰行：正文为空，不参与「视图里还剩哪些对话」的断言
    fn empty_notice() -> LedgerMessage {
        LedgerMessage::notice(MessageSender::new(MessageSender::SYSTEM), "")
    }

    /// 视图里的对话正文：空正文（回退动作的装饰行）不算对话内容
    fn view_texts(messages: &[LedgerMessage]) -> Vec<&str> {
        messages
            .iter()
            .filter_map(|message| message.text_content())
            .filter(|text| !text.is_empty())
            .collect()
    }

    fn search_timeline(
        conn: &Connection,
        agent_id: &str,
        query: &str,
        limit: usize,
    ) -> Vec<LedgerMessage> {
        timeline_rows(conn, agent_id)
            .unwrap()
            .into_iter()
            .filter(|row| {
                row.message
                    .text_content()
                    .is_some_and(|text| text.contains(query))
            })
            .take(limit)
            .map(|row| row.message)
            .collect()
    }

    /// 清空边界：恢复会话时只重放清空之后的消息（/clear 的持久一半）。
    /// 只清内存不落边界，会让「界面空了、恢复后又全回来」
    #[test]
    fn cleared_boundary_resets_replay() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        append(
            &conn,
            "s1",
            Some("s1"),
            &LedgerMessage::user("清空前的话"),
            "t",
        )
        .unwrap();
        write_history(&conn, "s1", Some("s1"), &HistoryWrite::Clear, "t").unwrap();
        append(
            &conn,
            "s1",
            Some("s1"),
            &LedgerMessage::user("清空后的话"),
            "t",
        )
        .unwrap();

        let derived = effective_messages(&conn, "s1").unwrap();
        assert_eq!(derived.len(), 1, "只该剩清空之后那条: {derived:?}");
        assert_eq!(
            derived[0].text_content(),
            Some("清空后的话"),
            "清空边界之前的消息不能重放回来"
        );

        let shown: Vec<LedgerMessage> = timeline_rows(&conn, "s1")
            .unwrap()
            .into_iter()
            .map(|row| row.message)
            .collect();
        assert_eq!(shown.len(), 1, "展示和搜索同样以清空后的对话为准");
        assert!(search_timeline(&conn, "s1", "清空前", 10).is_empty());
    }

    /// 压缩边界晚于快照期间新增消息写入时，base_len 之后的条目重放必须保留。
    /// 只保存摘要和尾部会把边界之前的后加消息一起清掉，恢复后静默丢历史。
    #[test]
    fn compact_replay_keeps_messages_added_after_snapshot() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        let snapshot: Vec<LedgerMessage> = (0..6)
            .map(|i| LedgerMessage::user(format!("m{i}")))
            .collect();
        for message in &snapshot {
            append(&conn, "s1", Some("s1"), message, "t").unwrap();
        }
        append(
            &conn,
            "s1",
            Some("s1"),
            &LedgerMessage::user("after-1"),
            "t",
        )
        .unwrap();
        append(
            &conn,
            "s1",
            Some("s1"),
            &LedgerMessage::user("after-2"),
            "t",
        )
        .unwrap();
        write_history(
            &conn,
            "s1",
            Some("s1"),
            &HistoryWrite::Compact {
                summary: LedgerMessage::compact(MessageSender::new(MessageSender::USER), "summary"),
                // 取代前 4 条（m0..m3），保留尾部 m4、m5
                replaced_messages: snapshot.len() - 2,
            },
            "t",
        )
        .unwrap();

        let derived = effective_messages(&conn, "s1").unwrap();
        let texts: Vec<&str> = derived
            .iter()
            .filter_map(LedgerMessage::text_content)
            .collect();
        assert_eq!(texts, ["summary", "m4", "m5", "after-1", "after-2"]);
    }

    /// 压缩边界按 seq 判定：回退过的行还留在账本上，数条数会把它们重新数回视图。
    #[test]
    fn compact_replay_uses_seq_boundary_not_row_count() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        for i in 0..6 {
            append(
                &conn,
                "s1",
                Some("s1"),
                &LedgerMessage::user(format!("m{i}")),
                "t",
            )
            .unwrap();
        }
        // 回退到 m2：m3..m5 留在账本上，但已经不在视图里
        write_history(
            &conn,
            "s1",
            Some("s1"),
            &HistoryWrite::Rewind {
                target_seq: 2,
                snapshot_point: None,
                reason: "test".into(),
                notice: LedgerMessage::user("rewound"),
            },
            "t",
        )
        .unwrap();

        let view_len = effective_messages(&conn, "s1").unwrap().len();
        write_history(
            &conn,
            "s1",
            Some("s1"),
            &HistoryWrite::Compact {
                summary: LedgerMessage::compact(MessageSender::new(MessageSender::USER), "summary"),
                // 只取代回退后视图的第一条，边界落在 seq 0
                replaced_messages: 1,
            },
            "t",
        )
        .unwrap();

        let derived = effective_messages(&conn, "s1").unwrap();
        let texts: Vec<&str> = derived
            .iter()
            .filter_map(LedgerMessage::text_content)
            .collect();
        assert_eq!(
            texts.len(),
            view_len,
            "压缩只该换成一条摘要，不应把回退掉的行数回来: {texts:?}"
        );
        assert_eq!(texts[0], "summary");
        assert!(
            !texts
                .iter()
                .any(|text| text == &"m3" || text == &"m4" || text == &"m5"),
            "回退掉的消息不能出现在压缩后的视图里: {texts:?}"
        );
    }

    /// 压缩只影响模型视图：界面历史保留压缩之前的全部消息，只留一个边界标记。
    #[test]
    fn history_page_keeps_messages_before_compact_boundary() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        for i in 0..6 {
            append(
                &conn,
                "s1",
                Some("s1"),
                &LedgerMessage::user(format!("m{i}")),
                "t",
            )
            .unwrap();
        }
        write_history(
            &conn,
            "s1",
            Some("s1"),
            &HistoryWrite::Compact {
                summary: LedgerMessage::compact(MessageSender::new(MessageSender::USER), "summary"),
                replaced_messages: 4,
            },
            "t",
        )
        .unwrap();

        let page = history_page(&conn, "s1", None, 100).unwrap();
        let texts: Vec<&str> = page
            .entries
            .iter()
            .filter_map(|entry| match entry {
                HistoryEntry::Message { message, .. } => message.text_content(),
                _ => None,
            })
            .collect();
        assert_eq!(
            texts,
            ["m0", "m1", "m2", "m3", "m4", "m5"],
            "压缩不能从界面历史里删消息: {texts:?}"
        );
        assert!(
            page.entries
                .iter()
                .any(|entry| matches!(entry, HistoryEntry::CompactBoundary { .. })),
            "压缩处要留一个边界标记"
        );
    }

    #[test]
    fn compact_boundary_carries_only_a_preview() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        append(
            &conn,
            "s1",
            Some("s1"),
            &LedgerMessage::user("before compact"),
            "t",
        )
        .unwrap();
        write_history(
            &conn,
            "s1",
            Some("s1"),
            &HistoryWrite::Compact {
                summary: LedgerMessage::compact(
                    MessageSender::new(MessageSender::USER),
                    "x".repeat(100_000),
                ),
                replaced_messages: 1,
            },
            "t",
        )
        .unwrap();

        let page = history_page(&conn, "s1", None, 100).unwrap();
        let boundary = page
            .entries
            .iter()
            .find_map(|entry| match entry {
                HistoryEntry::CompactBoundary {
                    summary_preview, ..
                } => Some(summary_preview),
                _ => None,
            })
            .expect("压缩边界");

        assert_eq!(boundary.chars().count(), 240);
        // 历史页里能装摘要的位置只有这 240 字符的预览（见 HistoryEntry 的条目
        // 形状：完整摘要属于事件流），上面那条断言就是「没把全文复制过来」
        assert!(
            format!("{page:?}").len() < 4_096,
            "边界预览不能把完整压缩摘要复制进历史页"
        );
    }

    /// 分页预算按「消息条数」算：尾部堆满 run_ended 标记时，最新一页仍要
    /// 带满消息——按条目数分页会让「最新一页」一条消息都没有，界面当成
    /// 空会话（实拍：进入会话显示欢迎卡，往回滚才出历史）
    #[test]
    fn history_page_counts_messages_not_markers() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        for i in 0..5 {
            append(
                &conn,
                "s1",
                Some("s1"),
                &LedgerMessage::user(format!("m{i}")),
                "t",
            )
            .unwrap();
        }
        // 尾部堆 30 条运行结束标记（实拍会话里就有 99 条连续标记）
        for _ in 0..30 {
            write_history(
                &conn,
                "s1",
                Some("s1"),
                &HistoryWrite::RunEnded {
                    run: crate::agent::sessions::history::RunEnded {
                        outcome: crate::agent::sessions::history::RunOutcome::Completed,
                        error: None,
                        at: "t".into(),
                    },
                },
                "t",
            )
            .unwrap();
        }

        let page = history_page(&conn, "s1", None, 3).unwrap();
        let texts: Vec<String> = page
            .entries
            .iter()
            .filter_map(|entry| match entry {
                HistoryEntry::Message { message, .. } => message.text_content().map(str::to_string),
                _ => None,
            })
            .collect();
        assert_eq!(
            texts,
            ["m2".to_string(), "m3".to_string(), "m4".to_string()],
            "最新一页要带满 3 条消息（标记不占预算）: {texts:?}"
        );
    }

    /// 读失败必须交回调用方：返回一页空白会让界面把「读不出来」显示成
    /// 「这个会话没有历史」，用户无从知道自己的记录还在不在
    #[test]
    fn history_page_reports_read_failures_instead_of_an_empty_page() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        append(&conn, "s1", Some("s1"), &LedgerMessage::user("hi"), "t").unwrap();
        conn.execute("DROP TABLE agent_messages", []).unwrap();

        let error = history_page(&conn, "s1", None, 100)
            .expect_err("消息日志读不出来时必须报错，不能返回空页");
        assert!(
            error.to_string().contains("agent_messages"),
            "错误要指向读失败的那张表: {error}"
        );
    }

    /// 连续两次压缩：第二次的「被取代条数」从视图头数起（视图头是上一版
    /// 压缩消息，不是磁盘行 0）。按磁盘行号换算边界会把已压缩的内容在
    /// 重放时复活回来
    #[test]
    fn second_compaction_boundary_follows_the_view_head() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        for i in 0..6 {
            append(
                &conn,
                "s1",
                Some("s1"),
                &LedgerMessage::user(format!("m{i}")),
                "t",
            )
            .unwrap();
        }
        // 第一次：取代前 4 条（m0..m3），视图变 [S1, m4, m5]
        write_history(
            &conn,
            "s1",
            Some("s1"),
            &HistoryWrite::Compact {
                summary: LedgerMessage::compact(MessageSender::new(MessageSender::USER), "S1"),
                replaced_messages: 4,
            },
            "t",
        )
        .unwrap();
        // 第二次：取代视图前 2 条（S1 + m4），边界必须落在 m4 的 seq 上
        write_history(
            &conn,
            "s1",
            Some("s1"),
            &HistoryWrite::Compact {
                summary: LedgerMessage::compact(MessageSender::new(MessageSender::USER), "S2"),
                replaced_messages: 2,
            },
            "t",
        )
        .unwrap();

        let texts: Vec<String> = effective_messages(&conn, "s1")
            .unwrap()
            .iter()
            .filter_map(|message| message.text_content().map(str::to_string))
            .collect();
        assert_eq!(
            texts,
            ["S2".to_string(), "m5".to_string()],
            "第二次压缩后只剩新摘要与未参与压缩的尾部: {texts:?}"
        );
    }

    /// replaced_messages = 0 的语义是「只写摘要、不取代任何东西」：重放时
    /// 原始消息全保留
    #[test]
    fn compact_with_zero_replaced_only_prepends_summary() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        for i in 0..3 {
            append(
                &conn,
                "s1",
                Some("s1"),
                &LedgerMessage::user(format!("m{i}")),
                "t",
            )
            .unwrap();
        }
        write_history(
            &conn,
            "s1",
            Some("s1"),
            &HistoryWrite::Compact {
                summary: LedgerMessage::compact(MessageSender::new(MessageSender::USER), "summary"),
                replaced_messages: 0,
            },
            "t",
        )
        .unwrap();

        let texts: Vec<String> = effective_messages(&conn, "s1")
            .unwrap()
            .iter()
            .filter_map(|message| message.text_content().map(str::to_string))
            .collect();
        assert_eq!(
            texts,
            [
                "summary".to_string(),
                "m0".to_string(),
                "m1".to_string(),
                "m2".to_string()
            ]
        );
    }

    /// 对话回退：物理行全保留、有效视图截断到目标边界、回退后还能继续追加。
    /// 这是 rewind 的核心不变量——不删旧事件，只改变派生视图
    #[test]
    fn rewind_truncates_effective_history_and_keeps_physical_rows() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        let seq_a = append(&conn, "s1", Some("s1"), &LedgerMessage::user("A"), "t").unwrap();
        let seq_b = append(&conn, "s1", Some("s1"), &LedgerMessage::user("B"), "t").unwrap();
        let seq_c = append(&conn, "s1", Some("s1"), &LedgerMessage::user("C"), "t").unwrap();
        // 回退到 B（含），把 C 回退掉
        write_history(
            &conn,
            "s1",
            Some("s1"),
            &HistoryWrite::Rewind {
                target_seq: seq_b,
                snapshot_point: None,
                reason: "undo".into(),
                notice: empty_notice(),
            },
            "t",
        )
        .unwrap();
        // 回退后继续追加：D 应该接在 B 之后
        let seq_d = append(&conn, "s1", Some("s1"), &LedgerMessage::user("D"), "t").unwrap();

        // 有效视图 = A, B, D（C 被回退掉，D 续上）
        let derived = effective_messages(&conn, "s1").unwrap();
        let texts = view_texts(&derived);
        assert_eq!(
            texts,
            vec!["A", "B", "D"],
            "回退后有效视图不对: {derived:?}"
        );

        // 物理行全保留：5 条都在（A/B/C/Rewound/D）
        let events = load_messages(&conn, "s1").unwrap();
        assert_eq!(events.len(), 5, "旧事件不得物理删除");
        assert!(events.iter().any(|e| e.seq == seq_a));
        assert!(events.iter().any(|e| e.seq == seq_b));
        assert!(events.iter().any(|e| e.seq == seq_c), "被回退的 C 仍在盘上");

        // 展示视图也截断（不展示被回退掉的 C）
        let shown: Vec<LedgerMessage> = timeline_rows(&conn, "s1")
            .unwrap()
            .into_iter()
            .map(|row| row.message)
            .collect();
        let shown_texts = view_texts(&shown);
        assert_eq!(
            shown_texts,
            vec!["A", "B", "D"],
            "展示视图也要截断: {shown:?}"
        );

        // 搜索与回退目标都基于当前有效视图：C 物理存在，但不能被找回或复活
        assert!(search_timeline(&conn, "s1", "C", 10).is_empty());
        assert_eq!(search_timeline(&conn, "s1", "D", 10).len(), 1);
        assert!(!rewind_target_visible(&conn, "s1", seq_c).unwrap());
        assert!(rewind_target_visible(&conn, "s1", seq_b).unwrap());

        let points = rewind_candidates(&conn, "s1").unwrap();
        let targets: Vec<i64> = points.iter().map(|point| point.target_seq).collect();
        assert_eq!(
            targets,
            vec![seq_a, seq_b, seq_d],
            "回退点只来自当前有效视图，最后一条完整消息也可选"
        );
        assert!(
            points
                .iter()
                .all(|point| point.point.id == format!("seq-{}", point.target_seq))
        );
    }

    /// 回退边界不能拆散 tool_use ↔ tool_result 配对；完整的才放行
    #[test]
    fn rewind_boundary_respects_tool_pairs() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);

        // 一轮完整工具交互：assistant tool_use + tool_result
        let use_msg = LedgerMessage::assistant_blocks(
            MessageSender::new(MessageSender::ASSISTANT),
            vec![ContentBlock::ToolUse {
                id: "call_1".into(),
                name: "read_file".into(),
                input: serde_json::json!({}),
            }],
        );
        let result_msg = LedgerMessage::tool_results(
            MessageSender::new(MessageSender::TOOL),
            vec![ContentBlock::ToolResult {
                tool_use_id: "call_1".into(),
                content: vec![ContentBlock::Text { text: "ok".into() }],
                is_error: false,
                artifact: None,
            }],
        );
        let seq_user = append(&conn, "s1", Some("s1"), &LedgerMessage::user("hi"), "t").unwrap();
        let seq_use = append(&conn, "s1", Some("s1"), &use_msg, "t").unwrap();
        let seq_result = append(&conn, "s1", Some("s1"), &result_msg, "t").unwrap();

        // 截到 tool_use 之后、tool_result 之前 → 孤儿 tool_use，不完整
        let mid = effective_messages_up_to(&conn, "s1", seq_use).unwrap();
        assert!(!tool_pairs_complete(&mid), "截在配对中间应判不完整");
        // 截到 tool_result 之后 → 完整
        let whole = effective_messages_up_to(&conn, "s1", seq_result).unwrap();
        assert!(tool_pairs_complete(&whole), "整轮工具交互应判完整");

        let points = rewind_candidates(&conn, "s1").unwrap();
        assert_eq!(
            points
                .iter()
                .map(|point| point.target_seq)
                .collect::<Vec<_>>(),
            vec![seq_user],
            "工具调用后、结果返回前不能提供回退点"
        );
        assert!(seq_result > seq_use);
    }

    #[test]
    fn rewind_candidates_keep_only_the_recent_window() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        let mut seqs = Vec::new();
        for index in 0..REWIND_POINT_LIMIT + 25 {
            seqs.push(
                append(
                    &conn,
                    "s1",
                    Some("s1"),
                    &LedgerMessage::user(format!("message-{index}")),
                    "t",
                )
                .unwrap(),
            );
        }

        let points = rewind_candidates(&conn, "s1").unwrap();

        assert_eq!(points.len(), REWIND_POINT_LIMIT);
        assert_eq!(points.first().unwrap().target_seq, seqs[25]);
        assert_eq!(points.last().unwrap().target_seq, *seqs.last().unwrap());
    }

    /// 多条 rewind 事件按 seq 顺序依次折叠，后一条以「当时」的投影为基准
    #[test]
    fn rewind_stacks_in_order() {
        let db = crate::repo::init_memory_db();
        let conn = crate::repo::init::lock_db(&db);
        let seq_a = append(&conn, "s1", Some("s1"), &LedgerMessage::user("A"), "t").unwrap();
        let seq_b = append(&conn, "s1", Some("s1"), &LedgerMessage::user("B"), "t").unwrap();
        let seq_c = append(&conn, "s1", Some("s1"), &LedgerMessage::user("C"), "t").unwrap();
        write_history(
            &conn,
            "s1",
            Some("s1"),
            &HistoryWrite::Rewind {
                target_seq: seq_b,
                snapshot_point: None,
                reason: "undo".into(),
                notice: empty_notice(),
            },
            "t",
        )
        .unwrap();
        append(&conn, "s1", Some("s1"), &LedgerMessage::user("D"), "t").unwrap();
        // 再回退到 A：A/B/C/D 全被截掉，只剩 A
        write_history(
            &conn,
            "s1",
            Some("s1"),
            &HistoryWrite::Rewind {
                target_seq: seq_a,
                snapshot_point: None,
                reason: "further".into(),
                notice: empty_notice(),
            },
            "t",
        )
        .unwrap();

        let derived = effective_messages(&conn, "s1").unwrap();
        let texts = view_texts(&derived);
        assert_eq!(texts, vec!["A"], "多条回退按序折叠: {derived:?}");
        assert!(seq_c > seq_b, "测试前提：seq 单调递增");
    }
}
