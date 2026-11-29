//! Session — 会话（运行期对象）：一个会话在内存里的自足代表
//!
//! 会话边界模型：会话是一段对话的归属边界，名下成员——一个主 agent（id 恒为
//! "main"）+ 若干子 agent——平铺在成员登记表里。组织归会话：查全景、找审批
//! 挂起者、空闲扫描、销毁取消，全部直接读写成员表，不经过主 agent。
//! AgentRuntime 是纯执行实体（见 runtime/agent.rs），不管组织。
//!
//! 模块组织（按变化的理由分文件：一个文件一处会变的地方，同属一个模块、
//! 共享一份不变量）：
//! - state — Session 本体：字段与成员行、构造、字段访问器、生命周期门
//! - chat — 输入侧：起轮、排队撤回、打断、投递入口
//! - notify — 任务侧：通知泵、任务终止与输出、退休前的交代
//! - roster — 对外视图：成员表查询与寻址、全景 / 快照 / 元数据投影
//! - permission — 审批与提问：权限快照、决定路由、用户上下文
//! - config — 配置落库：模型、思考档位、来源开关与持久化
//! - conversation — 对话事实：清空、回退、压缩、历史与目录列举
//! - subagents — 子 agent 池：出生、生命周期、通信、休眠与唤醒
//!
//! 对外接口的数据形状（错误类型等）在 types.rs；数据侧在 agent_messages /
//! agents 和 sessions 表；集合与生命周期在 manager.rs。

mod chat;
mod config;
mod conversation;
mod notify;
mod permission;
mod roster;
mod state;
mod subagents;

pub use roster::{AgentView, RosterEntry, SessionMetadata, SessionRoster, SessionView};
pub use state::Session;
pub(crate) use state::SessionInit;
