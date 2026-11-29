//! 数据库运行时基础设施
//!
//! 提供 Db 类型别名和锁管理。
//! 初始化逻辑在 repo/init.rs；会话事件持久化在 session_repo/（append、
//! recovery、projection、purge 各守一条事务不变量）；
//! 后台 bash 登记在 background_repo.rs。
//! （文档的块数据不在数据库里，在 wem-knowledge 的 wemd 包里。）

pub mod agent_repo;
pub mod background_repo;
pub(crate) mod init;
mod schema;
pub mod session_repo;

pub use init::{Db, init_db, init_memory_db, lock_db};
