//! 契约的 SQLite 实现：SqliteDb 持有连接并实现四张契约面，SqliteTx 是事务里的句柄。
//! SQL 按领域分文件（session / agents / tasks / knowledge），建表在 schema。

mod agents;
mod knowledge;
mod schema;
mod session;
mod tasks;

pub(crate) use schema::{create_session_schema, ensure_knowledge_schema};

use std::sync::Mutex;

use rusqlite::{Connection, Transaction};

use crate::RepoError;
use crate::rows::{
    AgentRow, BackgroundTaskRow, FolderRow, HistoryActionRow, InputRow, MessageRow, SessionRow,
};
use crate::store::{
    AgentStore, InputWrite, KnowledgeIndex, NewAgent, NewMessage, SessionStore, Store, TaskStore,
};

/// 一条连接的持有者。锁在内部拿，上层拿到的是 Arc<SqliteDb>：按领域操作调契约
/// 方法，要跨操作原子提交就用 transaction
pub struct SqliteDb {
    conn: Mutex<Connection>,
}

impl SqliteDb {
    pub(crate) fn new(conn: Connection) -> crate::Db {
        std::sync::Arc::new(Self {
            conn: Mutex::new(conn),
        })
    }

    /// 一笔事务：闭包里的句柄同时是三张领域操作面；闭包返回 Err 整笔回滚，
    /// 连接锁一直握到提交或回滚之后——闭包里读到的就是本事务写下的
    pub fn transaction<T>(
        &self,
        f: impl FnOnce(&dyn Store) -> Result<T, RepoError>,
    ) -> Result<T, RepoError> {
        let conn = crate::lock(&self.conn);
        let tx = conn.unchecked_transaction()?;
        let outcome = f(&SqliteTx { tx: &tx });
        match outcome {
            Ok(value) => {
                tx.commit()?;
                Ok(value)
            }
            Err(error) => Err(error),
        }
    }

    /// 测试与迁移直连。业务代码不经这里——它绕过了契约，也绕过了错误翻译
    pub fn with_connection<R>(&self, f: impl FnOnce(&Connection) -> R) -> R {
        let conn = crate::lock(&self.conn);
        f(&conn)
    }
}

/// 事务里的句柄：只借用调用方那笔事务，绝不自己提交
struct SqliteTx<'a> {
    tx: &'a Transaction<'a>,
}

/// 同一张操作面在连接与事务句柄上各实现一次：差别只在连接怎么拿
macro_rules! store_impls {
    ($($trait:ident { $(fn $name:ident($($arg:ident: $ty:ty),*) -> $ret:ty => $func:path;)* })*) => {
        $(
            impl $trait for SqliteDb {
                $(fn $name(&self, $($arg: $ty),*) -> $ret {
                    let conn = crate::lock(&self.conn);
                    $func(&conn, $($arg),*)
                })*
            }
            impl<'a> $trait for SqliteTx<'a> {
                $(fn $name(&self, $($arg: $ty),*) -> $ret {
                    $func(&self.tx, $($arg),*)
                })*
            }
        )*
    };
}

store_impls! {
    SessionStore {
        fn append_message(message: NewMessage<'_>, now: &str) -> Result<i64, RepoError> => session::append_message;
        fn insert_history_action(agent_id: &str, at_seq: i64, type_name: &str, payload: &str, now: &str) -> Result<(), RepoError> => session::insert_history_action;
        fn materialize_session(session_id: &str, folder: &str, now: &str) -> Result<(), RepoError> => session::materialize_session;
        fn touch_session(session_id: Option<&str>, now: &str) -> Result<(), RepoError> => session::touch_session;
        fn write_input(agent_id: &str, write: InputWrite<'_>, now: &str) -> Result<(), RepoError> => session::write_input;
        fn delete_session_facts(session_id: &str, agent_ids: &[String]) -> Result<(), RepoError> => session::delete_session_facts;
        fn messages_after(agent_id: &str, after_seq: i64) -> Result<Vec<MessageRow>, RepoError> => session::messages_after;
        fn recent_tool_calls(agent_id: &str, limit: usize) -> Result<Vec<MessageRow>, RepoError> => session::recent_tool_calls;
        fn history_actions(agent_id: &str) -> Result<Vec<HistoryActionRow>, RepoError> => session::history_actions;
        fn history_action_payloads_since(agent_id: &str, from_at_seq: i64) -> Result<Vec<String>, RepoError> => session::history_action_payloads_since;
        fn pending_inputs(agent_id: &str) -> Result<Vec<InputRow>, RepoError> => session::pending_inputs;
        fn has_messages(agent_id: &str) -> Result<bool, RepoError> => session::has_messages;
        fn max_message_seq(agent_id: &str) -> Result<Option<i64>, RepoError> => session::max_message_seq;
        fn session_exists(session_id: &str) -> Result<bool, RepoError> => session::session_exists;
        fn session_folder(session_id: &str) -> Result<Option<String>, RepoError> => session::session_folder;
        fn sessions(folder: Option<&str>) -> Result<Vec<SessionRow>, RepoError> => session::sessions;
        fn folders() -> Result<Vec<FolderRow>, RepoError> => session::folders;
    }
    AgentStore {
        fn upsert_sub_agent(agent: NewAgent<'_>, started_at: &str) -> Result<(), RepoError> => agents::upsert_sub_agent;
        fn upsert_main_agent(id: &str, session_id: &str, config: &str, now: &str) -> Result<(), RepoError> => agents::upsert_main_agent;
        fn set_agent_config(id: &str, config: &str, now: &str) -> Result<usize, RepoError> => agents::set_agent_config;
        fn agent_config(id: &str) -> Result<Option<String>, RepoError> => agents::agent_config;
        fn agent_exists(id: &str) -> Result<bool, RepoError> => agents::agent_exists;
        fn update_agent_status(id: &str, status: &str, outcome_summary: &str, now: &str) -> Result<(), RepoError> => agents::update_agent_status;
        fn update_agent_summary(id: &str, status: &str, summary: &str, outcome_summary: &str, now: &str) -> Result<(), RepoError> => agents::update_agent_summary;
        fn release_agent(id: &str, summary: &str, now: &str) -> Result<(), RepoError> => agents::release_agent;
        fn agents_in_session(session_id: &str) -> Result<Vec<AgentRow>, RepoError> => agents::agents_in_session;
        fn recover_interrupted_agents(now: &str) -> Result<usize, RepoError> => agents::recover_interrupted_agents;
    }
    TaskStore {
        fn insert_running_task(id: &str, origin_session: &str, origin_agent: &str, summary: &str, started_at: &str) -> Result<(), RepoError> => tasks::insert_running;
        fn settle_task(id: &str, status: &str, outcome_summary: &str, settled_at: &str) -> Result<(), RepoError> => tasks::settle;
        fn recover_interrupted_tasks(now: &str) -> Result<usize, RepoError> => tasks::recover_interrupted;
        fn delete_tasks(ids: &[String]) -> Result<(), RepoError> => tasks::delete_many;
        fn tasks_in_session(session_id: &str) -> Result<Vec<BackgroundTaskRow>, RepoError> => tasks::list_by_session;
    }
}

impl KnowledgeIndex for SqliteDb {
    fn replace_doc(
        &self,
        doc: &crate::DocRows,
        path: &str,
        file: crate::FileFacts,
    ) -> Result<(), RepoError> {
        let conn = crate::lock(&self.conn);
        knowledge::replace_doc(&conn, doc, path, file)
    }
    fn relocate_doc(
        &self,
        doc_id: &str,
        path: &str,
        file: crate::FileFacts,
    ) -> Result<(), RepoError> {
        let conn = crate::lock(&self.conn);
        knowledge::relocate_doc(&conn, doc_id, path, file)
    }
    fn remove_doc(&self, doc_id: &str) -> Result<(), RepoError> {
        let conn = crate::lock(&self.conn);
        knowledge::remove_doc(&conn, doc_id)
    }
    fn clear_docs(&self) -> Result<(), RepoError> {
        let conn = crate::lock(&self.conn);
        knowledge::clear(&conn)
    }
    fn doc_by_path(&self, path: &str) -> Result<Option<crate::DocEntry>, RepoError> {
        let conn = crate::lock(&self.conn);
        knowledge::doc_by_path(&conn, path)
    }
    fn doc_of_block(&self, block_id: &str) -> Result<Option<String>, RepoError> {
        let conn = crate::lock(&self.conn);
        knowledge::doc_of_block(&conn, block_id)
    }
    fn doc_by_id(&self, doc_id: &str) -> Result<Option<crate::DocEntry>, RepoError> {
        let conn = crate::lock(&self.conn);
        knowledge::doc_by_id(&conn, doc_id)
    }
    fn docs(&self) -> Result<Vec<crate::DocEntry>, RepoError> {
        let conn = crate::lock(&self.conn);
        knowledge::docs(&conn)
    }
    fn refs_to(
        &self,
        target: &str,
        kind: crate::RefKind,
    ) -> Result<Vec<crate::Backlink>, RepoError> {
        let conn = crate::lock(&self.conn);
        knowledge::refs_to(&conn, target, kind)
    }
    fn search(
        &self,
        query: &str,
        doc: Option<&str>,
        limit: usize,
    ) -> Result<Vec<crate::SearchHit>, RepoError> {
        let conn = crate::lock(&self.conn);
        knowledge::search(&conn, query, doc, limit)
    }
}
