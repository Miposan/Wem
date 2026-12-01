//! 会话数据访问层
//!
//! 消息历史（agent_messages）、历史操作（agent_history_ops）、会话索引
//!（sessions）与待处理输入（agent_inputs）的领域侧。SQL 在 wem-db 的 SessionStore。
//!
//! 按事务不变量分文件，不按表分——哪些写入必须一次提交，就住在同一个文件：
//!
//! | 文件 | 不变量 |
//! |------|--------|
//! | append.rs | 追加事实：消息与历史操作在同一事务提交，会话索引随同维护 |
//! | recovery.rs | 崩溃恢复：建登记行（索引行唯一的建行处）、排队输入入队与认领转正 |
//! | projection.rs | 读投影：日志折叠成各视图、历史分页、回退点、会话列表 |
//!
//! 会话销毁（六张表一次删净）的事务在 wem-db 的 delete_session_facts 里，这里只转出。

mod append;
mod projection;
mod recovery;

use wem_db::Db;

pub use append::append;
pub(crate) use append::{append_message_json, write_history};
pub(crate) use projection::tool_pairs_complete;
pub use projection::{
    FolderSummary, HistoryEntry, HistoryPage, LoadedMessage, RewindCandidate, RewindPoint,
    RewindPointKind, SessionSummary, effective_messages, effective_messages_up_to, exists,
    has_messages, history_page, list_folders, list_session_summaries, load_actions, load_messages,
    load_messages_after, load_recent_tool_calls, max_seq, rewind_candidates,
    rewind_committed_after, rewind_target_visible, session_folder, timeline_rows,
};
pub(crate) use recovery::folder_of;
pub(crate) use recovery::write_input;
pub use recovery::{claim_pending_queued_inputs, materialize};

/// 会话销毁的事实面一次删除；文件目录由上层在事务成功后再清理
pub fn delete_session_facts(
    db: &Db,
    session_id: &str,
    agent_ids: &[String],
) -> Result<(), wem_db::RepoError> {
    wem_db::SessionStore::delete_session_facts(db.as_ref(), session_id, agent_ids)
}
