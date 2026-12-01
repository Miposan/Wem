//! 会话库初始化。连接、PRAGMA、建表都在 wem-db；这里只加产品侧那句完成提示。

use wem_db::DbInitError;

pub use wem_db::{Db, init_memory_db};

/// 初始化文件数据库：建会话与 agent 的表。
pub fn init_db(path: &str) -> Result<Db, DbInitError> {
    let db = wem_db::init_db(path)?;

    if std::env::var("WEM_QUIET").is_err() {
        println!("📦 数据库初始化完成: {path}");
    }
    Ok(db)
}
