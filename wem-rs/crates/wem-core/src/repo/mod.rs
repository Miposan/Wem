//! 数据库运行时基础设施
//!
//! 提供 Db 类型别名和锁管理。
//! 初始化逻辑在 repo/init.rs；聊天室事件持久化在 chat_room_repo.rs。
//! （block 数据由 LoroDoc 承载，见 knowledge/storage。）

pub(crate) mod init;
pub mod chat_room_repo;
mod schema;

pub use init::{Db, init_db, init_memory_db, lock_db};
