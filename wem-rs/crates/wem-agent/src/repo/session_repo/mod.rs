//! Session 数据访问层
//!
//! 消息历史（agent_messages）、历史操作（agent_history_ops）、会话索引
//! （sessions）与待处理输入（agent_inputs）的数据访问层。
//!
//! 按事务不变量分文件，不按表分——哪些写入必须一次提交，就住在同一个文件：
//!
//! | 文件 | 不变量 |
//! |------|--------|
//! | append.rs | 追加事实：消息与历史操作在同一事务提交，会话索引随同维护 |
//! | recovery.rs | 崩溃恢复：建登记行（索引行唯一的建行处）、排队输入入队与认领转正 |
//! | projection.rs | 读投影：日志折叠成各视图、历史分页、回退点、会话列表 |
//! | purge.rs | 会话销毁：一次事务删净会话事实面 |

mod append;
mod projection;
mod purge;
mod recovery;

pub use append::append;
pub(crate) use append::{append_in_transaction, write_history};

pub(crate) use projection::tool_pairs_complete;
pub use projection::{
    MessageRow, RewindCandidate, effective_messages, effective_messages_up_to, exists,
    has_messages, history_page, list_folders, list_session_summaries, load_actions, load_messages,
    load_messages_after, load_recent_tool_calls, max_seq, rewind_candidates,
    rewind_committed_after, rewind_target_visible, session_folder, timeline_rows,
};

pub use purge::delete_session_facts;

pub(crate) use recovery::write_input;
pub use recovery::{claim_pending_queued_inputs, materialize};
