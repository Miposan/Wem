//! 一个协议命名空间一个文件：文件名就是命名空间前缀，一个方法一个函数。
//!
//! 处理函数的形状只有一种：解出自己那几个参数，调应用层，把结果交回去
//! （Result<Value, AppError>）。哪个函数配哪个方法名，全在 api/mod.rs 的那一张表里；
//! 回包编号与错误码翻译在 api/wire/reply.rs 与 api/error.rs。
//!
//! - session / sessions — session.* / sessions.*
//! - agent / info — agent.* 与 folders.*、server.info、folder.info
//! - workspaces / documents / blocks / assets — 知识库的四个命名空间
//! - settings / audio — settings.* / audio.*
//! - api_key — agent.* 与 audio.* 共用的配置表单 api_key 打码与还原（不是命名空间）

pub(crate) mod agent;
pub(crate) mod api_key;
pub(crate) mod assets;
pub(crate) mod audio;
pub(crate) mod blocks;
pub(crate) mod documents;
pub(crate) mod info;
pub(crate) mod session;
pub(crate) mod sessions;
pub(crate) mod settings;
pub(crate) mod workspaces;
