//! 存储契约：按领域操作切，不按表切。一次操作要碰几张表（追加消息顺带维护会话
//! 索引、销毁会话横跨六张表）是实现的事，调用方只说「做什么」。
//!
//! 契约由本 crate 的 SqliteDb 实现；上层只认识这里的东西，装配时把实现交进去。
//! 要跨操作原子提交的地方（出生登记 + 首条消息、排队输入转正 + 销账）由调用方
//! 用 SqliteDb::transaction 编排，闭包里拿到的句柄同时是三张领域操作面（Store）。

use crate::RepoError;
use std::sync::Arc;

use crate::rows::*;

/// 追加的一条消息：正文是 LedgerMessage 的 JSON。
/// folder 给出 = 这条消息开启会话（首条用户消息，物化索引行，folder 从配置推一次）；
/// counted = 这条消息计入会话索引的消息数（历史里可见的种类）。两者都是领域规则，
/// 由调用方判定
pub struct NewMessage<'a> {
    pub agent_id: &'a str,
    pub session_id: Option<&'a str>,
    pub kind: &'a str,
    pub payload: &'a str,
    /// 首条用户消息派生会话标题用（消息首块文本截 80 字符）
    pub title: &'a str,
    pub folder: Option<&'a str>,
    pub counted: bool,
}

/// 排队输入的一次变动：入队一条（delivery 与正文都是 JSON）或按 id 销账
pub enum InputWrite<'a> {
    Enqueue {
        id: &'a str,
        delivery: &'a str,
        payload: &'a str,
    },
    Claim {
        ids: &'a [String],
    },
}

/// 子 agent 的登记行：config 是 AgentConfig 的 JSON
pub struct NewAgent<'a> {
    pub id: &'a str,
    pub origin_session: &'a str,
    pub parent: &'a str,
    pub name: &'a str,
    pub summary: &'a str,
    pub config: &'a str,
}

/// 会话事实面：消息日志、历史操作、排队输入、会话索引，以及一次销毁
pub trait SessionStore {
    // ─── 写 ───

    /// 追加一条消息（seq 取房内 MAX+1）并同步维护会话索引，交回 seq
    fn append_message(&self, message: NewMessage<'_>, now: &str) -> Result<i64, RepoError>;
    /// 写一条历史操作，挂在本 agent 的 at_seq 处
    fn insert_history_action(
        &self,
        agent_id: &str,
        at_seq: i64,
        type_name: &str,
        payload: &str,
        now: &str,
    ) -> Result<(), RepoError>;
    /// 建会话索引行：缺行才建，已有行一个字节都不动
    fn materialize_session(
        &self,
        session_id: &str,
        folder: &str,
        now: &str,
    ) -> Result<(), RepoError>;
    /// 只动索引行的 updated_at
    fn touch_session(&self, session_id: Option<&str>, now: &str) -> Result<(), RepoError>;
    fn write_input(
        &self,
        agent_id: &str,
        write: InputWrite<'_>,
        now: &str,
    ) -> Result<(), RepoError>;
    /// 会话销毁的事实面一次删除（自带事务）。文件目录由上层在事务成功后再清理
    fn delete_session_facts(&self, session_id: &str, agent_ids: &[String])
    -> Result<(), RepoError>;

    // ─── 读 ───

    /// after_seq 之后的消息，按 seq 升序
    fn messages_after(&self, agent_id: &str, after_seq: i64) -> Result<Vec<MessageRow>, RepoError>;
    /// 最近 limit 条带工具块的消息，新的在前
    fn recent_tool_calls(&self, agent_id: &str, limit: usize)
    -> Result<Vec<MessageRow>, RepoError>;
    /// 全部历史操作，按 at_seq、seq 升序
    fn history_actions(&self, agent_id: &str) -> Result<Vec<HistoryActionRow>, RepoError>;
    /// at_seq 不早于 from_at_seq 的历史操作正文
    fn history_action_payloads_since(
        &self,
        agent_id: &str,
        from_at_seq: i64,
    ) -> Result<Vec<String>, RepoError>;
    /// 未销账的排队输入，按入队序
    fn pending_inputs(&self, agent_id: &str) -> Result<Vec<InputRow>, RepoError>;
    fn has_messages(&self, agent_id: &str) -> Result<bool, RepoError>;
    /// 最大的消息序号；没有消息是 None 而非 0——seq 0 就是第一条消息
    fn max_message_seq(&self, agent_id: &str) -> Result<Option<i64>, RepoError>;
    fn session_exists(&self, session_id: &str) -> Result<bool, RepoError>;
    /// 会话归属的权威读点，原样交回（空串 = 全局会话）；没有索引行是 None
    fn session_folder(&self, session_id: &str) -> Result<Option<String>, RepoError>;
    /// 会话索引行（按 updated_at DESC；folder 过滤：None = 全部）
    fn sessions(&self, folder: Option<&str>) -> Result<Vec<SessionRow>, RepoError>;
    fn folders(&self) -> Result<Vec<FolderRow>, RepoError>;
}

/// agent 登记面：主/子 agent 的当前身份、配置与生命周期
pub trait AgentStore {
    /// 登记子 agent（已有行则更新状态、配置与时间）
    fn upsert_sub_agent(&self, agent: NewAgent<'_>, started_at: &str) -> Result<(), RepoError>;
    /// 登记主 agent（已有行则更新归属、配置与时间）
    fn upsert_main_agent(
        &self,
        id: &str,
        session_id: &str,
        config: &str,
        now: &str,
    ) -> Result<(), RepoError>;
    /// 换配置，交回改动的行数（0 = 没有登记行）
    fn set_agent_config(&self, id: &str, config: &str, now: &str) -> Result<usize, RepoError>;
    /// 登记配置的 JSON；没有行是 None，行在但读不出来是 Err——两者不能混
    fn agent_config(&self, id: &str) -> Result<Option<String>, RepoError>;
    fn agent_exists(&self, id: &str) -> Result<bool, RepoError>;
    /// 状态迁移（idle / hibernated / running …）；outcome_summary 记最近一轮的结果尾部
    fn update_agent_status(
        &self,
        id: &str,
        status: &str,
        outcome_summary: &str,
        now: &str,
    ) -> Result<(), RepoError>;
    /// 换任务摘要并迁移状态（子 agent 收到新一轮任务时）
    fn update_agent_summary(
        &self,
        id: &str,
        status: &str,
        summary: &str,
        outcome_summary: &str,
        now: &str,
    ) -> Result<(), RepoError>;
    /// 释放子 agent（自带事务）：清掉它的排队输入，状态置 released；日志留作归档
    fn release_agent(&self, id: &str, summary: &str, now: &str) -> Result<(), RepoError>;
    /// 按会话查登记行，启动时间倒序
    fn agents_in_session(&self, session_id: &str) -> Result<Vec<AgentRow>, RepoError>;
    /// 启动恢复：残留 running 的子 agent 置 interrupted，交回恢复行数
    fn recover_interrupted_agents(&self, now: &str) -> Result<usize, RepoError>;
}

/// 后台命令登记面：哑进程没有事件流，元数据行足够
pub trait TaskStore {
    fn insert_running_task(
        &self,
        id: &str,
        origin_session: &str,
        origin_agent: &str,
        summary: &str,
        started_at: &str,
    ) -> Result<(), RepoError>;
    fn settle_task(
        &self,
        id: &str,
        status: &str,
        outcome_summary: &str,
        settled_at: &str,
    ) -> Result<(), RepoError>;
    /// 启动恢复：残留 running 置 interrupted，交回恢复行数
    fn recover_interrupted_tasks(&self, now: &str) -> Result<usize, RepoError>;
    /// 删掉已被内存登记表淘汰的终态行；单条失败只记日志
    fn delete_tasks(&self, ids: &[String]) -> Result<(), RepoError>;
    /// 按会话查登记行，启动时间倒序
    fn tasks_in_session(&self, session_id: &str) -> Result<Vec<BackgroundTaskRow>, RepoError>;
}

/// 事务里拿到的句柄同时是三张领域操作面
pub trait Store: SessionStore + AgentStore + TaskStore {}

impl<T: SessionStore + AgentStore + TaskStore> Store for T {}

/// 共享句柄也是存储面：上层拿着 Arc<SqliteDb> 直接当契约用（`&db` coerce 成
/// `&dyn SessionStore`），不必先解引用
macro_rules! forward_through_arc {
    ($($trait:ident { $(fn $name:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)* })*) => {
        $(
            impl<T: $trait + ?Sized> $trait for Arc<T> {
                $(fn $name(&self, $($arg: $ty),*) -> $ret {
                (**self).$name($($arg),*)
                })*
            }
        )*
    };
}

forward_through_arc! {
    SessionStore {
        fn append_message(message: NewMessage<'_>, now: &str) -> Result<i64, RepoError>;
        fn insert_history_action(agent_id: &str, at_seq: i64, type_name: &str, payload: &str, now: &str) -> Result<(), RepoError>;
        fn materialize_session(session_id: &str, folder: &str, now: &str) -> Result<(), RepoError>;
        fn touch_session(session_id: Option<&str>, now: &str) -> Result<(), RepoError>;
        fn write_input(agent_id: &str, write: InputWrite<'_>, now: &str) -> Result<(), RepoError>;
        fn delete_session_facts(session_id: &str, agent_ids: &[String]) -> Result<(), RepoError>;
        fn messages_after(agent_id: &str, after_seq: i64) -> Result<Vec<MessageRow>, RepoError>;
        fn recent_tool_calls(agent_id: &str, limit: usize) -> Result<Vec<MessageRow>, RepoError>;
        fn history_actions(agent_id: &str) -> Result<Vec<HistoryActionRow>, RepoError>;
        fn history_action_payloads_since(agent_id: &str, from_at_seq: i64) -> Result<Vec<String>, RepoError>;
        fn pending_inputs(agent_id: &str) -> Result<Vec<InputRow>, RepoError>;
        fn has_messages(agent_id: &str) -> Result<bool, RepoError>;
        fn max_message_seq(agent_id: &str) -> Result<Option<i64>, RepoError>;
        fn session_exists(session_id: &str) -> Result<bool, RepoError>;
        fn session_folder(session_id: &str) -> Result<Option<String>, RepoError>;
        fn sessions(folder: Option<&str>) -> Result<Vec<SessionRow>, RepoError>;
        fn folders() -> Result<Vec<FolderRow>, RepoError>;
    }
    AgentStore {
        fn upsert_sub_agent(agent: NewAgent<'_>, started_at: &str) -> Result<(), RepoError>;
        fn upsert_main_agent(id: &str, session_id: &str, config: &str, now: &str) -> Result<(), RepoError>;
        fn set_agent_config(id: &str, config: &str, now: &str) -> Result<usize, RepoError>;
        fn agent_config(id: &str) -> Result<Option<String>, RepoError>;
        fn agent_exists(id: &str) -> Result<bool, RepoError>;
        fn update_agent_status(id: &str, status: &str, outcome_summary: &str, now: &str) -> Result<(), RepoError>;
        fn update_agent_summary(id: &str, status: &str, summary: &str, outcome_summary: &str, now: &str) -> Result<(), RepoError>;
        fn release_agent(id: &str, summary: &str, now: &str) -> Result<(), RepoError>;
        fn agents_in_session(session_id: &str) -> Result<Vec<AgentRow>, RepoError>;
        fn recover_interrupted_agents(now: &str) -> Result<usize, RepoError>;
    }
    TaskStore {
        fn insert_running_task(id: &str, origin_session: &str, origin_agent: &str, summary: &str, started_at: &str) -> Result<(), RepoError>;
        fn settle_task(id: &str, status: &str, outcome_summary: &str, settled_at: &str) -> Result<(), RepoError>;
        fn recover_interrupted_tasks(now: &str) -> Result<usize, RepoError>;
        fn delete_tasks(ids: &[String]) -> Result<(), RepoError>;
        fn tasks_in_session(session_id: &str) -> Result<Vec<BackgroundTaskRow>, RepoError>;
    }
}

/// 知识索引面：按篇替换，回答四个问题（哪篇在哪个文件、块属于哪篇、谁引用了、哪里出现过）
/// 工作空间句柄会跨线程持有，所以要求 Send + Sync
pub trait KnowledgeIndex: Send + Sync {
    /// 按篇替换索引行，同时记下它在哪个文件里；同一路径上原来的文档让位
    fn replace_doc(&self, doc: &DocRows, path: &str, file: FileFacts) -> Result<(), RepoError>;
    /// 文件换路径或原地重存：只更新路径、时间和大小，不重算行
    fn relocate_doc(&self, doc_id: &str, path: &str, file: FileFacts) -> Result<(), RepoError>;
    /// 一篇文档消失了，删掉它的全部行
    fn remove_doc(&self, doc_id: &str) -> Result<(), RepoError>;
    /// 清空全部索引行（表与版本号留着）
    fn clear_docs(&self) -> Result<(), RepoError>;
    fn doc_by_path(&self, path: &str) -> Result<Option<DocEntry>, RepoError>;
    fn doc_of_block(&self, block_id: &str) -> Result<Option<String>, RepoError>;
    fn doc_by_id(&self, doc_id: &str) -> Result<Option<DocEntry>, RepoError>;
    /// 全部文档，按路径排
    fn docs(&self) -> Result<Vec<DocEntry>, RepoError>;
    /// 谁引用了某个目标，连同引用方的正文与所在文档的标题；同一块只算一条
    fn refs_to(&self, target: &str, kind: RefKind) -> Result<Vec<Backlink>, RepoError>;
    /// 全文检索；doc 给了只搜那一篇，limit 超过上限的按上限算
    fn search(
        &self,
        query: &str,
        doc: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SearchHit>, RepoError>;
}
