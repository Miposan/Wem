//! App 根状态机
//!
//! - state：App 本体、运行阶段（AppPhase）、占着输入的模态（Modal）与构造
//! - agent_comm：与 daemon 的连接、当前会话、事件通道与所有 pending 标记
//! - env：环境快照（model / git / token 用量）与界面共用的派生算式
//! - stall：运行态「为何在等」的判据（静默够久才说话）

pub mod agent_comm;
pub mod env;
mod stall;
mod state;

pub use agent_comm::{AgentComm, PendingPermissionCtx};
pub use env::EnvInfo;
pub use state::{App, AppPhase, Modal};
