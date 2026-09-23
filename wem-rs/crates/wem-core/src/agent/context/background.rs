//! 后台压缩任务 — soft 线触发、与执行重叠进行的摘要请求（压缩 v2）
//!
//! 流程：快照消息（短锁 clone 后立即放锁，摘要全程不持任何锁）→ LLM 摘要
//! （网络等待，秒到分钟级）→ 结果入 ContextManager 待应用槽，等下一个
//! step 边界（assemble 开头）应用。执行期间 loop 照常跑、消息照常落流——
//! 差量安全由 CompactOutcome.base_len 保证（应用时快照之后新增的消息原样保留）。
//!
//! 生命周期挂会话级令牌（job.cancel）：轮级 abort 不取消——压缩是维护任务
//! 不属执行，已发出的请求跑完不浪费；会话销毁时 cancel。
//! 模型路由（policy.compact_model 优先、回退会话模型）在触发点完成，
//! 本模块只管收活干活。

use std::sync::Arc;

use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use super::compact::summarize;
use super::ContextManager;
use crate::agent::provider::Provider;

/// 后台压缩任务的全部依赖（触发点打包，spawn 带走）。
/// 内存上下文在管理器里，快照从 cm 取——不依赖 session 句柄
pub(crate) struct BackgroundCompactJob {
    pub cm: Arc<Mutex<ContextManager>>,
    pub provider: Arc<dyn Provider>,
    pub model: String,
    pub keep_tail: usize,
    /// 会话级取消令牌（destroy 时 cancel；轮级 abort 不碰）
    pub cancel: CancellationToken,
}

/// 触发检查 + spawn。两处触发源（calibrate 真实 usage / assemble 出口估算）
/// 共用本入口——去重靠 ContextManager 内部状态位（进行中 / 待应用 / 压不动
/// 上限都会拒绝）。
pub(crate) async fn schedule_compact(cm: &Arc<Mutex<ContextManager>>, mut job: BackgroundCompactJob) {
    {
        let mut guard = cm.lock().await;
        if !guard.should_schedule_compact() {
            return;
        }
        guard.mark_compact_started();
    }
    job.cm = cm.clone();
    tokio::spawn(run(job));
}

/// 任务体：快照 → 摘要（select 会话级取消）→ 结果入槽 / 失败复位。
/// 失败与取消都复位 in_flight——下次触发可再试（取消场景下会话已在销毁，
/// 复位只是保持状态一致，无实际后果）
async fn run(job: BackgroundCompactJob) {
    // 快照：短锁 clone（锁只护拷贝的瞬间，摘要全程不持锁）
    let messages: Vec<_> = {
        let cm = job.cm.lock().await;
        cm.context().iter().map(|v| v.message.clone()).collect()
    };
    let result = tokio::select! {
        _ = job.cancel.cancelled() => None,
        r = summarize(&messages, "", job.provider.as_ref(), &job.model, job.keep_tail) => Some(r),
    };
    let mut guard = job.cm.lock().await;
    match result {
        Some(Ok(outcome)) => guard.mark_compact_done(outcome),
        _ => guard.mark_compact_failed(),
    }
}
