//! Wem Agent Core — 内核：领域与执行层
//!
//! 这里放引擎本身：上下文装配、压缩、计量，权限引擎，工具平台，后台作业框架，
//! 事件、账本与执行循环。会话层与应用层（SessionRegistry、
//! 落库、音频、产品配置合流）在 wem-agent；本 crate 不认识它们，依赖只有
//! 一个方向：wem-agent → 本 crate（tests/dependencies.rs 钉着）。
//!
//! 四条硬边界，每条一个理由：
//! - 不碰盘：产物、快照、指纹都走注入的存储接口，本 crate 不知道目录布局
//! - 不起进程：起进程是业务的手艺（wem-agent 的 agent/process）；
//!   hook/runner.rs 是唯一例外——那是明确要起进程的框架钩子
//! - 不认识会话：只收一个不透明的作用域关联键，不解释、不查询、不判断归属
//! - 没有文案：模型可见的字符串全在业务侧（PromptText 的实现），这里只有接口

#![warn(unreachable_pub)]

pub mod agent;
pub mod model;
pub mod provider;
pub mod vocabulary;

#[cfg(test)]
mod tests;
