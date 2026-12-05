//! ContextTransform — 压缩在循环面前的唯一出口
//!
//! 判据（压缩线、压不动上限）、手段（后台摘要、就地压缩）、压缩模型路由都在这里；
//! 循环只在三个固定的点叫它：用量校准后与装配出口估算后的触发、装配出口取
//! 压不动警告、provider 报超长后的就地恢复。装配期应用待应用的压缩结果仍归
//! pipeline（assemble 开头），不经过这里。

use std::sync::{Arc, RwLock};

use crate::model::ModelRegistry;
use crate::provider::Provider;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use super::background::{BackgroundCompactJob, schedule_compact};
use crate::agent::context::ContextManager;
use crate::agent::ledger::PersistFn;
use crate::agent::runtime::config::AgentConfig;

/// 压缩的出口：触发、通知、超窗恢复，判据与手段全在实现里
#[async_trait::async_trait]
pub trait ContextTransform: Send + Sync {
    /// 触发点（用量校准后 / 装配出口估算后）：过了压缩线就起后台摘要，下个
    /// step 边界应用。去重、压不动上限、压缩模型路由都在实现里
    async fn schedule(
        &self,
        context: &Arc<Mutex<ContextManager>>,
        run_provider: &Option<Arc<dyn Provider>>,
        agent_config: &AgentConfig,
    );

    /// 装配出口：压不动的警告取一次（取走即清）
    async fn take_stalled_notice(&self, context: &Arc<Mutex<ContextManager>>) -> Option<String>;

    /// 超窗恢复：填账 → 就地压缩。返回是否压成；没压成由调用方走普通失败路径
    async fn recover_overflow(
        &self,
        context: &Arc<Mutex<ContextManager>>,
        provider: &Arc<dyn Provider>,
    ) -> bool;
}

/// 默认实现。后台摘要任务挂作用域级令牌：轮级 abort 不取消——压缩是维护任务
/// 不属执行，已发出的请求跑完不浪费；作用域销毁才取消
pub struct ContextCompactor {
    models: Arc<RwLock<ModelRegistry>>,
    persist: PersistFn,
    scope_cancel: CancellationToken,
}

impl ContextCompactor {
    pub fn new(
        models: Arc<RwLock<ModelRegistry>>,
        persist: PersistFn,
        scope_cancel: CancellationToken,
    ) -> Self {
        Self {
            models,
            persist,
            scope_cancel,
        }
    }
}

#[async_trait::async_trait]
impl ContextTransform for ContextCompactor {
    /// 用量越过压缩线（compact_threshold）且内部状态允许时 spawn 后台摘要任务。
    /// 去重靠 ContextManager 内部状态位。模型路由：policy.compact_model 优先
    ///（注册表查不到时回退本轮正在用的模型）
    async fn schedule(
        &self,
        context: &Arc<Mutex<ContextManager>>,
        run_provider: &Option<Arc<dyn Provider>>,
        agent_config: &AgentConfig,
    ) {
        let Some(run_provider) = run_provider.clone() else {
            return;
        };
        let compact_model = {
            let cm = context.lock().await;
            cm.policy().compact_model.clone()
        };
        // compact_model 优先：provider 必须跟着模型一起换——模型与 provider
        // 是注册表里成对的路由信息，沿用本轮的 provider 调别家模型只会
        // 反复 400（无限重试烧钱）。查不到回退本轮正在用的模型
        let provider = match compact_model {
            Some(m) => {
                let registry = self.models.read().unwrap_or_else(|e| e.into_inner());
                registry
                    .resolve_route(
                        &m,
                        agent_config.temperature,
                        agent_config.thinking.as_deref(),
                    )
                    .map(|(_, provider)| provider)
                    .unwrap_or(run_provider)
            }
            None => run_provider,
        };
        schedule_compact(
            context,
            BackgroundCompactJob {
                provider,
                cancel: self.scope_cancel.clone(),
            },
        )
        .await
    }

    /// 压缩压不动（达 compact_max_retries）：警告一次，此后不再自动触发。
    /// 标记住在 ContextManager（组装末尾置位），这里取走交循环广播
    async fn take_stalled_notice(&self, context: &Arc<Mutex<ContextManager>>) -> Option<String> {
        let mut cm = context.lock().await;
        cm.take_compact_stalled()
            .then(|| cm.prompt().compact_stalled())
    }

    /// 填账：provider 报告超长说明真实用量已到边际，把账填满到窗口上限——
    /// 重新组装时的触线判据（占用 = max(估算, 已用)）跟着顶到线上：这次压缩
    /// 压得不够的话，下一次组装会再触线，而不是盲目重发
    async fn recover_overflow(
        &self,
        context: &Arc<Mutex<ContextManager>>,
        provider: &Arc<dyn Provider>,
    ) -> bool {
        context.lock().await.usage_fill_to_max();
        let persist = self.persist.clone();
        match context
            .lock()
            .await
            .compact(provider.as_ref(), &persist, None)
            .await
        {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!(error = %e, "超窗恢复的压缩失败，放弃重发");
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::context::{ContextManager, ContextPolicy, ContextTransform};
    use crate::agent::ledger::{HistoryWrite, LedgerMessage, MessageKind};
    use crate::provider::{GenerationStream, ProviderError, ToolDef};
    use crate::vocabulary::ProviderMessage;

    /// 摘要替身：要么给一段短摘要，要么失败
    struct SummaryProvider {
        fail: bool,
    }

    #[async_trait::async_trait]
    impl Provider for SummaryProvider {
        async fn stream_generation(
            &self,
            _system: &str,
            _messages: &[ProviderMessage],
            _tools: &[ToolDef],
        ) -> Result<GenerationStream, ProviderError> {
            unreachable!("压缩不走流式生成");
        }

        async fn complete_generation(
            &self,
            _system: &str,
            _messages: &[ProviderMessage],
            _tools: &[ToolDef],
        ) -> Result<String, ProviderError> {
            if self.fail {
                Err(ProviderError::StreamParse("摘要失败".into()))
            } else {
                Ok("摘要".into())
            }
        }
    }

    /// 一台压缩器 + 记账的 persist：落了几次 Compact 就是被调用压缩几次的证据
    fn compactor_with_ledger() -> (ContextCompactor, Arc<std::sync::atomic::AtomicUsize>) {
        let compacts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&compacts);
        let persist: PersistFn = Arc::new(move |write| {
            if matches!(write, HistoryWrite::Compact { .. }) {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            Ok(())
        });
        let compactor = ContextCompactor::new(
            Arc::new(RwLock::new(ModelRegistry::empty())),
            persist,
            CancellationToken::new(),
        );
        (compactor, compacts)
    }

    /// 六条 20k 的正文（120k，装不进 100k 窗口）
    fn overflowed_context() -> ContextManager {
        let mut cm = ContextManager::with_max(
            ContextPolicy::default(),
            100_000,
            Arc::new(crate::tests::TestPrompt::default()),
            Arc::new(crate::tests::TestProbe),
        );
        cm.set_messages(
            (0..6)
                .map(|_| LedgerMessage::user("字".repeat(20_000)))
                .collect(),
        );
        cm
    }

    /// 超窗恢复两步：先把账填到窗口上限，再就地压缩。压缩失败时账不回滚——
    /// 下次组装的触线判据仍认这笔账，而不是盲目重发
    #[tokio::test]
    async fn overflow_recovery_fills_the_usage_then_folds_in_place() {
        let (compactor, compacts) = compactor_with_ledger();

        let cm = Arc::new(Mutex::new(overflowed_context()));
        let failing: Arc<dyn Provider> = Arc::new(SummaryProvider { fail: true });
        assert!(
            !compactor.recover_overflow(&cm, &failing).await,
            "压缩失败就放弃重发"
        );
        assert_eq!(
            cm.lock().await.snapshot().used,
            100_000,
            "账已填到窗口上限，失败也不回滚"
        );
        assert_eq!(compacts.load(std::sync::atomic::Ordering::SeqCst), 0);

        let ok: Arc<dyn Provider> = Arc::new(SummaryProvider { fail: false });
        assert!(compactor.recover_overflow(&cm, &ok).await, "压缩成功才重发");
        assert_eq!(
            compacts.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "就地压缩落一次账"
        );
        let guard = cm.lock().await;
        assert_eq!(guard.messages()[0].kind(), MessageKind::Compact);
        assert_eq!(guard.messages().len(), 5, "摘要 + 保留的尾部 4 条");
    }

    /// 压不动的警告只交接一次：循环取走即清，不重复广播
    #[tokio::test]
    async fn stalled_notice_is_handed_over_once() {
        let (compactor, _) = compactor_with_ledger();
        let mut cm = ContextManager::with_max(
            ContextPolicy::default(),
            1_000,
            Arc::new(crate::tests::TestPrompt::default()),
            Arc::new(crate::tests::TestProbe),
        );
        cm.calibrate(crate::vocabulary::Usage {
            input_tokens: 900,
            output_tokens: 10,
            ..Default::default()
        });
        cm.record_compact_effect();
        cm.record_compact_effect();
        let cm = Arc::new(Mutex::new(cm));

        assert_eq!(
            compactor.take_stalled_notice(&cm).await.as_deref(),
            Some("<compact-stalled>"),
            "达上限：警告交给循环"
        );
        assert_eq!(
            compactor.take_stalled_notice(&cm).await,
            None,
            "取走即清，不重复"
        );
    }
}
