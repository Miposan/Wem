//! 后台压缩任务 — 压缩线（compact_threshold）触发、与执行重叠的摘要请求
//!
//! 流程：快照消息（短锁 clone 后立即放锁，摘要全程不持任何锁）→ LLM 摘要
//! （网络等待，秒到分钟级）→ 结果入 ContextManager 待应用槽，等下一个
//! step 边界（assemble 开头）应用。执行期间 loop 照常跑、消息照常写入消息历史——
//! 差量安全由 MessageFold.snapshot_len 保证（应用时快照之后新增的消息原样保留）。
//!
//! 生命周期挂会话级令牌（job.cancel）：轮级 abort 不取消——压缩是维护任务
//! 不属执行，已发出的请求跑完不浪费；会话销毁时 cancel。
//! 模型路由（policy.compact_model 优先、回退会话模型）在触发点完成，
//! 本模块只管收活干活。

use std::sync::Arc;

use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use super::compact::summarize;
use crate::agent::context::ContextManager;
use crate::provider::Provider;

/// 后台压缩任务的全部依赖（触发点打包，spawn 带走）。
/// cm 不在这里——schedule_compact 的参数是唯一来源（单通道传依赖）
pub(crate) struct BackgroundCompactJob {
    pub(crate) provider: Arc<dyn Provider>,
    /// 会话级取消令牌（destroy 时 cancel；轮级 abort 不碰）
    pub(crate) cancel: CancellationToken,
}

/// 触发检查 + spawn。两处触发源（calibrate 真实 usage / assemble 出口估算）
/// 共用本入口——去重靠 ContextManager 内部状态位（进行中 / 待应用 / 压不动
/// 上限都会拒绝）。
pub(crate) async fn schedule_compact(cm: &Arc<Mutex<ContextManager>>, job: BackgroundCompactJob) {
    let (request, job_id) = {
        let mut guard = cm.lock().await;
        let Some(request) = guard.take_summary_request() else {
            return;
        };
        // 压缩触发留痕（可观测 3.9）：前后用量事后从 Usage 事件可对
        let snap = guard.snapshot();
        tracing::info!(used = snap.used, max = snap.max, "compact scheduled");
        (request, guard.mark_compact_started())
    };
    tokio::spawn(run(cm.clone(), job, request, job_id));
}

/// 任务体：快照 → 摘要（select 会话级取消）→ 结果入槽 / 失败复位。
/// 失败与取消都复位 in_flight——下次触发可再试（取消场景下会话已在销毁，
/// 复位只是保持状态一致，无实际后果）
async fn run(
    cm: Arc<Mutex<ContextManager>>,
    job: BackgroundCompactJob,
    request: super::compact::SummaryRequest,
    job_id: u64,
) {
    // 快照：短锁 clone（锁只护拷贝的瞬间，摘要全程不持锁）
    let (messages, prompt) = {
        let cm = cm.lock().await;
        (cm.messages().to_vec(), cm.prompt().clone())
    };
    let result = tokio::select! {
        _ = job.cancel.cancelled() => None,
        r = summarize(
            &messages,
            Some(&request),
            job.provider.as_ref(),
            request.keep_tail_messages,
            prompt.as_ref(),
        ) => Some(r),
    };
    let mut guard = cm.lock().await;
    match result {
        Some(Ok(fold)) => {
            if !guard.mark_compact_done(job_id, fold) {
                tracing::debug!(job_id, "后台压缩结果已失效，丢弃");
            }
        }
        _ => guard.mark_compact_failed(job_id),
    }
}
