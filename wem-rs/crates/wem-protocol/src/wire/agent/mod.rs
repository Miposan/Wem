//! agent 的协议：客户端和服务端之间传的、关于 agent 的形状。
//!
//! - config — 一个 agent 的配置（能力面）
//! - session — 会话：摘要、完整快照、名下的执行单元、创建请求
//! - run — 输入怎么投递，一轮运行怎么收尾
//! - pending — 等用户处理的审批和提问
//! - snapshot — 一个 agent 的快照：状态、历史、用量
//! - rewind — 对话回退点，以及回到快照点的结果
//! - edit_snapshots — 编辑快照点（改文件之前存下的那几份）
//! - files — 会话工作目录的一层内容
//! - model — 模型清单
//! - mcp — MCP 来源连不上的原因
//! - event — 事件
//! - content — 内容块与工具结果引用
//! - sender — 消息发送者
//! - message — 消息
//! - context — 上下文的策略、运行时信息和用量
//! - permission — 权限规则与判定
//! - stats — 统计快照
//! - audio — 语音输入
//! - kind — agent 的身份：角色与主 agent 的逻辑 id
//!
//! 不出线的邻居：配置文件的形状（Hook、provider 端点、上下文策略、语音后端）
//! 在同 crate 的 settings；注入片段的渲染在 wem-tui（只有它实现），发给模型的
//! 消息投影在 wem-agent-core 的 provider 层，出线投影在 daemon。

pub mod audio;
pub mod config;
pub mod content;
pub mod context;
pub mod edit_snapshots;
pub mod event;
pub mod files;
pub mod kind;
pub mod mcp;
pub mod message;
pub mod model;
pub mod pending;
pub mod permission;
pub mod rewind;
pub mod run;
pub mod sender;
pub mod session;
pub mod snapshot;
pub mod stats;
