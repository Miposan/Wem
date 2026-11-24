//! agent 的协议：客户端和服务端之间传的、关于 agent 的形状。
//!
//! - config — 一个 agent 的配置和角色
//! - session — 会话：摘要、完整快照、名下的执行单元、创建请求
//! - run — 输入怎么投递，一轮运行怎么收尾
//! - pending — 等用户处理的审批和提问
//! - snapshot — 一个 agent 的快照：状态、历史、用量
//! - rewind — 对话回退点
//! - event — 事件
//! - message — 消息
//! - context — 上下文的策略、运行时信息和用量
//! - permission — 权限规则与判定
//! - hooks — 钩子
//! - provider — 模型和提供商
//! - injection — 注入上下文的片段
//! - stats — 统计快照
//! - audio — 语音输入

pub mod audio;
pub mod config;
pub mod context;
pub mod event;
pub mod hooks;
pub mod injection;
pub mod message;
pub mod pending;
pub mod permission;
pub mod provider;
pub mod rewind;
pub mod run;
pub mod session;
pub mod snapshot;
pub mod stats;
