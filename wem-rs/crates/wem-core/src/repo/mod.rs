//! 数据库运行时基础设施
//!
//! 提供 Db 类型别名和锁管理。
//! 初始化逻辑在 repo/init.rs；session 持久化在 session_repo.rs。
//! （block 数据由 LoroDoc 承载，见 knowledge/storage；本模块只剩 session 基础设施。）

pub(crate) mod init;
pub mod session_repo;
mod schema;

pub use init::{Db, init_db, init_memory_db, lock_db};

#[cfg(test)]
pub(crate) mod tests {
    pub use crate::repo::init::tests::init_test_db;
}
