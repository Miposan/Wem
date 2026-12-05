//! BackgroundExecutor — 执行器契约：框架管它，执行器管起
//!
//! 框架（本目录其余五件）负责登记、终态防护、通知、输出预算、时限与交接；
//! 执行器只回答两件事：这个 payload 怎么起、怎么停。结束由执行器显式宣布
//!（经 guard），不从输出流推断；停法由执行器给（登记时声明的停止入口），
//! 框架到点只调它。实现住业务侧（进程、远程、索引各自一种）

use std::any::Any;
use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::handoff::BackgroundHandle;

/// 作业说明。payload 由执行器自己解释（命令与 cwd、索引请求……），框架不看内容
pub struct BackgroundSpec {
    /// 发起 / 拥有这个作业的 agent（完成通知回给它）
    pub owner: String,
    /// 界面上这条作业的摘要（模型给的一句话说明优先）
    pub summary: String,
    pub payload: Arc<dyn Any + Send + Sync>,
    /// 以前台方式起：调用方先等句柄里的 completion；放弃等待后调 handoff
    pub foreground: bool,
    /// 时限：到点仍 Running 则框架标 TimedOut 并调执行器给的停法
    pub deadline: Option<Duration>,
}

/// 起不来（登记之前的失败；起进程本身的失败由执行器在监视里落成终态）
#[derive(Debug)]
pub struct BackgroundError {
    pub reason: String,
}

impl BackgroundError {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

#[async_trait::async_trait]
pub trait BackgroundExecutor: Send + Sync {
    /// 起一个作业：登记、令牌、终态、通知都经框架；cancel 是作用域级令牌
    ///（作用域销毁时作业随之终止）
    async fn start(
        &self,
        spec: BackgroundSpec,
        cancel: CancellationToken,
    ) -> Result<BackgroundHandle, BackgroundError>;

    /// 是否支持前台转后台。不支持的执行器收到 foreground 的 spec 直接拒
    fn supports_handoff(&self) -> bool {
        false
    }

    /// 前台放弃等待：同一作业转后台继续跑。返回 true = 结果已抢先交回前台
    async fn handoff(&self, _handle: &BackgroundHandle) -> bool {
        false
    }
}
