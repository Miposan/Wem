//! 数据库运行时基础设施
//!
//! 提供 Db 类型别名和锁管理。
//! 初始化逻辑在 repo/init.rs；会话事件持久化在 session_repo/（append、
//! recovery、projection、purge 各守一条事务不变量）；
//! 后台 bash 登记在 background_repo.rs。
//! （block 数据由 LoroDoc 承载，见 knowledge/storage。）

pub mod agent_repo;
pub mod background_repo;
pub(crate) mod init;
mod schema;
pub mod session_repo;

pub use init::{Db, init_db, init_memory_db, lock_db};
