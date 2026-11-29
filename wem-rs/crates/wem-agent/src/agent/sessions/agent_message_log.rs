//! AgentMessageLog — 一个 Agent 的 append-only LedgerMessage 历史门面。

use wem_provider::ContentBlock;

use crate::agent::ledger::{HistoryWrite, InputCommand, LedgerMessage};
use crate::repo::Db;

use super::history::HistoryPage;

#[derive(Clone)]
pub struct AgentMessageLog {
    agent_id: String,
    session_id: Option<String>,
    db: Option<Db>,
}

#[derive(Debug, Clone)]
pub(crate) struct MessageRecord {
    pub seq: i64,
    /// 落库时刻（UTC Unix 毫秒）：检索结果按时间标注
    pub created_at_ms: i64,
    pub message: LedgerMessage,
}

#[derive(Debug, Clone)]
pub(crate) struct MessageSearchHit {
    pub hit: MessageRecord,
    pub before: Vec<MessageRecord>,
    pub after: Vec<MessageRecord>,
}

impl AgentMessageLog {
    pub fn new(agent_id: String, db: Option<Db>) -> Self {
        Self {
            agent_id,
            session_id: None,
            db,
        }
    }

    pub fn main(agent_id: String, session_id: String, db: Option<Db>) -> Self {
        Self {
            agent_id,
            session_id: Some(session_id),
            db,
        }
    }

    pub fn append(&self, message: &LedgerMessage) -> Result<i64, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(-1);
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::append(
            &conn,
            &self.agent_id,
            self.session_id.as_deref(),
            message,
            &crate::time::now_iso(),
        )
        .map_err(|e| e.to_string())
    }

    pub(crate) fn write(&self, write: &HistoryWrite) -> Result<(), String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(());
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::write_history(
            &conn,
            &self.agent_id,
            self.session_id.as_deref(),
            write,
            &crate::time::now_iso(),
        )
        .map_err(|error| error.to_string())
    }

    pub(crate) fn write_input(&self, command: &InputCommand) -> Result<(), String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(());
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::write_input(
            &conn,
            &self.agent_id,
            command,
            &crate::time::now_iso(),
        )
        .map_err(|e| e.to_string())
    }

    pub fn rewind_committed_after(&self, target_seq: i64, before_seq: i64) -> Result<bool, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(false);
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::rewind_committed_after(
            &conn,
            &self.agent_id,
            target_seq,
            before_seq,
        )
        .map_err(|e| e.to_string())
    }

    pub fn effective_messages(&self) -> Result<Vec<LedgerMessage>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Vec::new());
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::effective_messages(&conn, &self.agent_id)
            .map_err(|e| e.to_string())
    }

    pub fn effective_messages_up_to(&self, up_to_seq: i64) -> Result<Vec<LedgerMessage>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Vec::new());
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::effective_messages_up_to(&conn, &self.agent_id, up_to_seq)
            .map_err(|e| e.to_string())
    }

    pub fn max_seq(&self) -> Result<Option<i64>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(None);
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::max_seq(&conn, &self.agent_id).map_err(|error| error.to_string())
    }

    pub fn rewind_target_visible(&self, target_seq: i64) -> Result<bool, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(false);
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::rewind_target_visible(&conn, &self.agent_id, target_seq)
            .map_err(|error| error.to_string())
    }

    pub fn rewind_candidates(
        &self,
    ) -> Result<Vec<crate::repo::session_repo::RewindCandidate>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Vec::new());
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::rewind_candidates(&conn, &self.agent_id)
            .map_err(|error| error.to_string())
    }

    /// 原子领取未消费输入：成功返回需要并入内存窗口的消息。
    pub fn claim_pending_queued_inputs(
        &self,
        session_id: &str,
    ) -> Result<Vec<LedgerMessage>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Vec::new());
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::claim_pending_queued_inputs(
            &conn,
            &self.agent_id,
            session_id,
            &crate::time::now_iso(),
        )
    }

    pub fn history_page(&self, cursor: Option<&str>, limit: usize) -> Result<HistoryPage, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(HistoryPage {
                entries: Vec::new(),
                next_cursor: None,
            });
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::history_page(&conn, &self.agent_id, cursor, limit)
            .map_err(|error| error.to_string())
    }

    pub fn search_timeline(&self, query: &str, limit: usize) -> Result<Vec<LedgerMessage>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Vec::new());
        };
        let conn = crate::repo::init::lock_db(db);
        let rows = crate::repo::session_repo::timeline_rows(&conn, &self.agent_id)
            .map_err(|error| error.to_string())?;
        // 与 search_archive 走同一个判据函数（见 message_matches）：两个检索
        // 入口对同一个 query 给出不同结果时，用户会以为搜索坏了
        let needle = query.to_lowercase();
        Ok(rows
            .into_iter()
            .filter(|row| message_matches(&row.message, &needle))
            .take(limit)
            .map(|row| row.message)
            .collect())
    }

    pub(crate) fn search_archive(
        &self,
        query: &str,
        limit: usize,
        context: usize,
    ) -> Result<Vec<MessageSearchHit>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Vec::new());
        };
        let conn = crate::repo::init::lock_db(db);
        let rows = crate::repo::session_repo::load_messages(&conn, &self.agent_id)
            .map_err(|error| error.to_string())?;
        Ok(search_rows(&rows, query, limit, context))
    }
}

fn search_rows(
    rows: &[crate::repo::session_repo::MessageRow],
    query: &str,
    limit: usize,
    context: usize,
) -> Vec<MessageSearchHit> {
    if limit == 0 {
        return Vec::new();
    }
    let needle = query.to_lowercase();
    let mut hits = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        if !message_matches(&row.message, &needle) {
            continue;
        }
        let start = index.saturating_sub(context);
        let end = (index + context + 1).min(rows.len());
        hits.push(MessageSearchHit {
            hit: record(row),
            before: rows[start..index].iter().map(record).collect(),
            after: rows[(index + 1)..end].iter().map(record).collect(),
        });
        if hits.len() >= limit {
            break;
        }
    }
    hits
}

fn record(row: &crate::repo::session_repo::MessageRow) -> MessageRecord {
    MessageRecord {
        seq: row.seq,
        created_at_ms: row.created_at_ms,
        message: row.message.clone(),
    }
}

/// 检索判据：正文、思考、工具名与参数、工具结果等一律参与匹配。
///
/// 两个检索入口（时间线内搜索 / 归档搜索）共用这一份——此前各写一遍，
/// 一个只看正文、一个看全部内容，同一个 query 给出不同结果
fn message_matches(message: &LedgerMessage, needle_lower: &str) -> bool {
    searchable_text(message).contains(needle_lower)
}

fn searchable_text(message: &LedgerMessage) -> String {
    let mut out = String::new();
    for block in message.content() {
        match block {
            ContentBlock::Text { text } | ContentBlock::Thinking { text, .. } => {
                out.push_str(text);
                out.push('\n');
            }
            ContentBlock::ToolUse { name, input, .. } => {
                out.push_str(name);
                out.push_str(&input.to_string());
                out.push('\n');
            }
            ContentBlock::ToolResult {
                content, artifact, ..
            } => {
                for block in content {
                    if let ContentBlock::Text { text } = block {
                        out.push_str(text);
                        out.push('\n');
                    }
                }
                if let Some(artifact) = artifact {
                    out.push_str(&artifact.model_reference());
                    out.push('\n');
                }
            }
            ContentBlock::Image { path } => {
                out.push_str(path);
                out.push('\n');
            }
        }
    }
    out.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::ledger::MessageKind;
    use crate::agent::ledger::MessageSender;
    use wem_provider::ContentBlock;

    #[test]
    fn archive_recovers_messages_removed_from_model_context() {
        let db = crate::repo::init_memory_db();
        let log = AgentMessageLog::new("agent-main".into(), Some(db));
        log.append(&LedgerMessage::user("keep src/old_path.rs in mind"))
            .unwrap();
        log.write(&HistoryWrite::Compact {
            summary: LedgerMessage::compact(
                MessageSender::new(MessageSender::SYSTEM),
                "Earlier work was summarized.",
            ),
            replaced_messages: 1,
        })
        .unwrap();

        let effective = log.effective_messages().unwrap();
        assert!(
            !effective.iter().any(|message| message
                .text_content()
                .is_some_and(|text| { text.contains("src/old_path.rs") })),
            "the original message should be compacted out of the active view"
        );

        let timeline = log.search_timeline("src/old_path.rs", 10).unwrap();
        assert_eq!(
            timeline.len(),
            1,
            "compaction changes the model context, not the client timeline"
        );
        let hits = log.search_archive("SRC/OLD_PATH.RS", 10, 1).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].hit.seq, 0);
        assert_eq!(hits[0].after.len(), 1);
        assert_eq!(hits[0].after[0].message.kind(), MessageKind::Compact);
    }

    #[test]
    fn clear_changes_timeline_but_preserves_archive() {
        let db = crate::repo::init_memory_db();
        let log = AgentMessageLog::new("agent-main".into(), Some(db));
        log.append(&LedgerMessage::user("cleared-needle")).unwrap();
        log.write(&HistoryWrite::Clear).unwrap();
        log.append(&LedgerMessage::user("current message")).unwrap();
        assert!(
            log.search_timeline("cleared-needle", 10)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            log.search_archive("cleared-needle", 10, 0).unwrap().len(),
            1
        );
    }

    #[test]
    fn search_covers_message_blocks_and_keeps_agents_isolated() {
        let db = crate::repo::init_memory_db();
        let main = AgentMessageLog::new("agent-main".into(), Some(db.clone()));
        let sub = AgentMessageLog::new("agent-sub".into(), Some(db));
        main.append(&LedgerMessage::assistant_blocks(
            MessageSender::ASSISTANT,
            vec![
                ContentBlock::Thinking {
                    text: "trace-needle".into(),
                    signature: None,
                },
                ContentBlock::ToolUse {
                    id: "call-1".into(),
                    name: "read_file".into(),
                    input: serde_json::json!({"path": "args-needle.rs"}),
                },
            ],
        ))
        .unwrap();
        main.append(&LedgerMessage::tool_result(
            "call-1",
            "result-needle from the compiler",
            false,
        ))
        .unwrap();
        sub.append(&LedgerMessage::user("sub-only-needle")).unwrap();

        assert_eq!(archive_hits(&main, "trace-needle").len(), 1);
        assert_eq!(archive_hits(&main, "args-needle").len(), 1);
        assert_eq!(archive_hits(&main, "result-needle").len(), 1);
        assert!(archive_hits(&main, "sub-only-needle").is_empty());
        assert_eq!(archive_hits(&sub, "sub-only-needle").len(), 1);
    }

    fn archive_hits(log: &AgentMessageLog, query: &str) -> Vec<MessageSearchHit> {
        log.search_archive(query, 10, 0).unwrap()
    }
}
