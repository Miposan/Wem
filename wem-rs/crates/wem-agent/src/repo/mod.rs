//! 会话库的领域侧：行到领域的折叠、事务的编排。
//!
//! SQL 在 wem-db（存储契约的 SQLite 实现），这里不认识 SQLite：拿到的行是 JSON
//! 正文，折成 LedgerMessage、历史页、会话摘要都在这里；AgentConfig 的序列化也
//! 留在 agent 侧——agents 表的形状由 wem-db 的行类型表达，内容怎么编码归这里。
//!
//! - init — 打开会话库（建表在 wem-db，这里只加产品侧那句完成提示）
//! - agent_repo — agent 登记：出生事务、状态迁移、释放、成员恢复
//! - session_repo — 消息历史：追加事实、崩溃恢复、读投影、销毁
//!
//! - background_repo — 后台命令登记：出生 insert running、落定 settle、退休恢复
//!
//! 文档的块数据不在数据库里，在 wem-knowledge 的 wemd 包里。

pub mod agent_repo;
pub mod background_repo;
mod init;
pub mod session_repo;

pub use init::{Db, init_db, init_memory_db};
