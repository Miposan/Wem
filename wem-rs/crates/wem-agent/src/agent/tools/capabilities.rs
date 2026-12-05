//! 工具能力包 — 产品塞给工具的能力，平台不认识它的内容。
//!
//! ToolContext.capabilities 是个 Any：内核只负责把它从装配点原样带到每次
//! 工具调用；起进程、查作业、投收件箱是产品能力，住在这里，工具经本文件的
//! 扩展方法取回。只有会话装配会构造 ToolContext，所以取回一定成功

use std::sync::Arc;

use wem_agent_core::agent::background::BackgroundRegistry;
use wem_agent_core::agent::tools::ToolContext;

use crate::agent::process::ProcessExecutor;
use crate::agent::sessions::notice_bus::NoticeBus;

pub(crate) struct ToolCapabilities {
    pub background: Arc<ProcessExecutor>,
    pub tasks: Arc<BackgroundRegistry>,
    /// 会话收件箱：定时器这类「到点叫人」的工具从这里投
    pub inbox: Arc<NoticeBus>,
}

/// 能力包的取回：只有会话装配会构 ToolContext，所以一定是 ToolCapabilities
fn tool_capabilities(ctx: &ToolContext) -> &ToolCapabilities {
    ctx.capabilities
        .downcast_ref::<ToolCapabilities>()
        .expect("ToolContext.capabilities 必须是会话装配塞入的 ToolCapabilities")
}

/// 工具取回能力包的入口
pub(crate) trait ToolContextCapabilities {
    fn background(&self) -> &Arc<ProcessExecutor>;
    fn tasks(&self) -> &Arc<BackgroundRegistry>;
    fn inbox(&self) -> &Arc<NoticeBus>;
}

impl ToolContextCapabilities for ToolContext {
    fn background(&self) -> &Arc<ProcessExecutor> {
        &tool_capabilities(self).background
    }

    fn tasks(&self) -> &Arc<BackgroundRegistry> {
        &tool_capabilities(self).tasks
    }

    fn inbox(&self) -> &Arc<NoticeBus> {
        &tool_capabilities(self).inbox
    }
}
