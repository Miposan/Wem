//! Agent 事件与请求（impl App 扩展，子模块入口）
//!
//! - events：AgentEvent 怎么落成界面状态（拉取、分派、收尾、连接守护）
//! - requests：用户动作怎么变成后台命令（提交、审批、提问、撤回、模型、终止）

mod events;
mod requests;
