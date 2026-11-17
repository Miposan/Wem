//! AgentMessageLog — 一个 Agent 的 append-only Message 历史门面。

use wem_protocol::message::{ContentBlock, Message};
use wem_protocol::session::AgentHistoryPage;

use super::history::HistoryWrite;
use super::input_commands::InputCommand;
use crate::repo::Db;

#[derive(Clone)]
pub struct AgentMessageLog {
    agent_id: String,
    session_id: Option<String>,
    db: Option<Db>,
}

#[derive(Debug, Clone)]
pub(crate) struct MessageRecord {
    pub seq: i64,
    pub message: Message,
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

    pub fn append(&self, message: &Message) -> Result<i64, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(-1);
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::append(
            &conn,
            &self.agent_id,
            self.session_id.as_deref(),
            message,
            &crate::util::now_iso(),
        )
        .map_err(|e| e.to_string())
    }

    pub fn write(&self, write: &HistoryWrite) -> Result<(), String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(());
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::write_history(
            &conn,
            &self.agent_id,
            self.session_id.as_deref(),
            write,
            &crate::util::now_iso(),
        )
        .map_err(|error| error.to_string())
    }

    /// 按时间筛选消息，范围为左闭右开的 UTC Unix 毫秒区间。
    pub fn messages_between(&self, start_ms: i64, end_ms: i64) -> Result<Vec<Message>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Vec::new());
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::messages_between(&conn, &self.agent_id, start_ms, end_ms)
            .map_err(|error| error.to_string())
    }

    pub fn write_input(&self, command: &InputCommand) -> Result<(), String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(());
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::write_input(
            &conn,
            &self.agent_id,
            command,
            &crate::util::now_iso(),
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

    pub fn effective_messages(&self) -> Result<Vec<Message>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Vec::new());
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::effective_messages(&conn, &self.agent_id)
            .map_err(|e| e.to_string())
    }

    pub fn effective_messages_up_to(&self, up_to_seq: i64) -> Result<Vec<Message>, String> {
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
        Ok(crate::repo::session_repo::max_seq(&conn, &self.agent_id))
    }

    pub fn rewind_target_visible(&self, target_seq: i64) -> Result<bool, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(false);
        };
        let conn = crate::repo::init::lock_db(db);
        Ok(crate::repo::session_repo::rewind_target_visible(
            &conn,
            &self.agent_id,
            target_seq,
        ))
    }

    pub fn rewind_candidates(
        &self,
    ) -> Result<Vec<crate::repo::session_repo::RewindCandidate>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Vec::new());
        };
        let conn = crate::repo::init::lock_db(db);
        Ok(crate::repo::session_repo::rewind_candidates(
            &conn,
            &self.agent_id,
        ))
    }

    /// 原子领取未消费输入：成功返回需要并入内存窗口的消息。
    pub fn claim_pending_queued_inputs(&self, session_id: &str) -> Result<Vec<Message>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Vec::new());
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::claim_pending_queued_inputs(
            &conn,
            &self.agent_id,
            session_id,
            &crate::util::now_iso(),
        )
    }

    pub fn tail(&self, n: usize) -> Result<Vec<Message>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Vec::new());
        };
        let conn = crate::repo::init::lock_db(db);
        Ok(crate::repo::session_repo::tail_messages(
            &conn,
            &self.agent_id,
            n,
        ))
    }

    pub fn display_messages(&self, offset: usize, limit: usize) -> Result<Vec<Message>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Vec::new());
        };
        let conn = crate::repo::init::lock_db(db);
        Ok(crate::repo::session_repo::display_messages(
            &conn,
            &self.agent_id,
            offset as i64,
            limit as i64,
        ))
    }

    pub fn history_page(
        &self,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<AgentHistoryPage, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(AgentHistoryPage {
                entries: Vec::new(),
                next_cursor: None,
            });
        };
        let conn = crate::repo::init::lock_db(db);
        Ok(crate::repo::session_repo::history_page(
            &conn,
            &self.agent_id,
            cursor,
            limit,
        ))
    }

    pub fn search_timeline(&self, query: &str, limit: usize) -> Result<Vec<Message>, String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(Vec::new());
        };
        let conn = crate::repo::init::lock_db(db);
        let rows = crate::repo::session_repo::timeline_rows(&conn, &self.agent_id)
            .map_err(|error| error.to_string())?;
        // 与 search_archive 同一判据（大小写不敏感）：两个检索入口对同一个
        // query 给出不同结果，用户会以为搜索坏了
        let needle = query.to_lowercase();
        Ok(rows
            .into_iter()
            .filter(|row| {
                row.message
                    .text_content()
                    .is_some_and(|text| text.to_lowercase().contains(&needle))
            })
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

    pub fn delete(&self) -> Result<(), String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(());
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::delete_agent_messages(&conn, &self.agent_id)
            .map_err(|e| e.to_string())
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
        if !searchable_text(&row.message).contains(&needle) {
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
        message: row.message.clone(),
    }
}

fn searchable_text(message: &Message) -> String {
    let mut out = String::new();
    for block in &message.content {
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
    use wem_protocol::message::{ContentBlock, MessageKind, MessageSender};

    #[test]
    fn archive_recovers_messages_removed_from_model_context() {
        let db = crate::repo::init_memory_db();
        let log = AgentMessageLog::new("agent-main".into(), Some(db));
        log.append(&Message::user("keep src/old_path.rs in mind"))
            .unwrap();
        log.write(&HistoryWrite::Compact {
            summary: Message::from_parts(
                MessageSender::SYSTEM,
                MessageKind::Compact,
                vec![ContentBlock::Text {
                    text: "Earlier work was summarized.".into(),
                }],
            ),
            retained_tail: Vec::new(),
            base_len: 1,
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
        assert_eq!(hits[0].after[0].message.kind, MessageKind::Compact);
    }

    #[test]
    fn clear_changes_timeline_but_preserves_archive() {
        let db = crate::repo::init_memory_db();
        let log = AgentMessageLog::new("agent-main".into(), Some(db));
        log.append(&Message::user("cleared-needle")).unwrap();
        log.write(&HistoryWrite::Clear).unwrap();
        log.append(&Message::user("current message")).unwrap();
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
        main.append(&Message::from_parts(
            MessageSender::ASSISTANT,
            MessageKind::Assistant,
            vec![
                ContentBlock::Thinking {
                    text: "trace-needle".into(),
                    signature: None,
                },
                ContentBlock::ToolUse {
                    id: "call-1".into(),
                    name: "file_read".into(),
                    input: serde_json::json!({"path": "args-needle.rs"}),
                },
            ],
        ))
        .unwrap();
        main.append(&Message::tool_result(
            "call-1",
            "result-needle from the compiler",
            false,
        ))
        .unwrap();
        sub.append(&Message::user("sub-only-needle")).unwrap();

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
