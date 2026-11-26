//! 组装管线 — 每个 Step 前处理有状态和异步的准备工作
//!
//! 顺序：⓪ Step 边界应用（后台压缩就绪结果）
//!      ① 采集环境、加载说明书、解析工具、组装 System
//!      ② 纯组装有序 ContextEntry，并对完整输入做预算预判
//!      ③ 超压缩线（compact_threshold）先机械折叠，装得下再挂后台摘要，
//!        仅窗口上限（context_budget）装不下时才同步压缩
//!      ④ 全量计量与压缩效果记录
//!
//! MessageView 保存有效消息；pipeline 与 composer 产出冻结的 ModelContext；
//! Provider 客户端只消费这份冻结产物。

use wem_protocol::agent::message::{Message, MessageKind, MessageSender};

use super::composer::{self, CompositionInput};
use super::environment::collect_environment;
use crate::agent::context::compaction::compact::{CompactOutcome, SummaryRequest};
use crate::agent::context::compaction::masking;
use crate::agent::context::compaction::unit::{compact_line_tokens, hot_window_tokens};
use crate::agent::context::manager::ContextPreview;
use crate::agent::context::metering::usage::estimate_tokens;
use crate::agent::context::{
    AssembleRequest, ContextManager, EnvironmentDelta, ModelContext, PreviewRequest,
};
use crate::agent::ledger::HistoryWrite;

pub(crate) async fn preview(
    cm: &ContextManager,
    req: PreviewRequest,
) -> Result<ContextPreview, String> {
    let PreviewRequest {
        user_context,
        agent_config,
        tools,
        tool_role,
        context_budget,
    } = req;

    let mut environment_section = String::new();
    let mut inject: Vec<Message> = Vec::new();
    let preview_policy = cm.policy_for(&agent_config);
    if preview_policy.include_environment {
        let env =
            collect_environment(&agent_config.working_dir, &user_context, cm.agent_roster()).await;
        match cm.environment_delta_for_preview(&env) {
            EnvironmentDelta::First => {
                environment_section = format!("\n\n{}", env.initial_section());
            }
            EnvironmentDelta::Changed(update) => {
                inject.push(Message::from_parts(
                    MessageSender::new(MessageSender::ENVIRONMENT),
                    MessageKind::Environment,
                    vec![wem_protocol::agent::message::ContentBlock::Text { text: update }],
                ));
            }
            EnvironmentDelta::Unchanged => {}
        }
    }

    let mut candidate_messages = cm.messages().to_vec();
    candidate_messages.extend(inject);
    let folder_doc = match cm.cached_folder_doc() {
        Some(document) => document.to_string(),
        None => super::folder_doc::load(&agent_config.working_dir).await,
    };
    let latest_tools = crate::agent::tools::AgentToolSet::resolve(
        &tools,
        tool_role,
        &agent_config.allowed_tools,
        &agent_config.enabled_sources,
        preview_policy.tool_schema_budget,
    );
    // 声明面（Provider 的 tools 参数）按最新解析结果——运行中新装的工具立即
    // 生效；system 里那份工具指南用的是冻结的那一份，保证 system 逐字节不变
    let guide_tools = cm
        .frozen_guide_tools()
        .cloned()
        .unwrap_or_else(|| latest_tools.clone());
    let system = super::system::assemble(
        &guide_tools,
        &agent_config.working_dir,
        agent_config.system_prompt_override.as_deref(),
        &folder_doc,
        agent_config.is_global,
    );
    let context = composer::compose(CompositionInput {
        messages: candidate_messages,
        system,
        runtime: environment_section,
        tool_set: latest_tools,
        context_budget,
        // 预览是只读快照：不走压缩循环（机械折叠/摘要只在 assemble 触发）
    })?;
    let usage = cm.preview_usage(
        &context.entries,
        context_budget,
        preview_policy.tool_schema_budget,
    );
    Ok(ContextPreview { context, usage })
}

pub(crate) async fn assemble(
    cm: &mut ContextManager,
    req: AssembleRequest,
) -> Result<ModelContext, String> {
    let AssembleRequest {
        user_context,
        agent_config,
        tools,
        tool_role,
        provider,
        persist,
    } = req;

    // 模型或策略切换后，旧摘要基于的是另一套运行配置，不能进入本 Step。
    // 必须在消费 pending 之前比较，否则刚切换后的第一个 Step 会误应用旧结果。
    cm.observe_run_identity(&agent_config.model, agent_config.context_policy.as_ref());

    // ── ⓪ step 边界应用：后台压缩的就绪结果 ──────────────────────
    // 摘要完成于任意时刻，但落 boundary + 折叠必须等配对完整的安全边界
    // （step 开始处：工具结果全就位后）——这就是「无感替换」的应用点。
    // 过期结果（快照后发生过其他折叠）应用会被守卫拒绝，只记日志
    let mut compacted = false;
    if let Some(outcome) = cm.take_pending_compact() {
        if outcome.base_len > cm.messages().len() {
            tracing::warn!(
                base_len = outcome.base_len,
                "后台压缩结果已过期（期间发生过其他折叠），丢弃"
            );
        } else {
            persist(HistoryWrite::Compact {
                summary: outcome.summary.clone(),
                replaced_messages: outcome.base_len.saturating_sub(outcome.keep_tail),
            })?;
            if !cm.apply_compact_to_messages(&outcome) {
                return Err("压缩结果在写入账本后失效".to_string());
            }
            compacted = true;
        }
    }

    // ── ①② 环境层 + 注入区 ────────────────────────────────────────
    // 环境：首次组装 → 快照进 system 静态尾部（缓存友好）；
    // 变化 → 注入区（MessageKind::Environment，不写日志——
    // 环境是当前状态不是历史事实，旧值没有理由占账本）
    let mut environment_section = String::new();
    let mut inject: Vec<Message> = Vec::new();
    if cm.policy().include_environment {
        let env =
            collect_environment(&agent_config.working_dir, &user_context, cm.agent_roster()).await;
        match cm.observe_environment(&env) {
            EnvironmentDelta::First => {
                environment_section = format!("\n\n{}", env.initial_section());
            }
            EnvironmentDelta::Changed(update) => {
                inject.push(Message::from_parts(
                    MessageSender::new(MessageSender::ENVIRONMENT),
                    MessageKind::Environment,
                    vec![wem_protocol::agent::message::ContentBlock::Text { text: update }],
                ));
            }
            EnvironmentDelta::Unchanged => {}
        }
    }

    // system：静态模板（override 或默认结构）+ 文件夹说明书 + 初始环境段。
    // 说明书首个 step 加载一次（cm 内缓存），之后零 IO
    let folder_doc = cm.folder_doc(&agent_config.working_dir).await.to_string();
    let latest_tools = crate::agent::tools::AgentToolSet::resolve(
        &tools,
        tool_role,
        &agent_config.allowed_tools,
        &agent_config.enabled_sources,
        cm.policy().tool_schema_budget,
    );
    // 压缩（含步骤开头应用的后台压缩结果）是「可以动前缀」的时机：
    // 它本来就要重写上下文，顺手把 system 里那份工具指南换成最新的一份
    if compacted {
        cm.refresh_guide_tools(&latest_tools);
    }
    let guide_tools = cm.guide_tools(&latest_tools);
    let mut system = super::system::assemble(
        &guide_tools,
        &agent_config.working_dir,
        agent_config.system_prompt_override.as_deref(),
        &folder_doc,
        agent_config.is_global,
    );
    // 摘要请求现算现用：复用「当前」system + 工具定义的前缀（缓存按前缀
    // 比对）——同步压缩成功会重建前缀，冻结在循环前的请求命不中新前缀，
    // 同一段历史就要全价重算
    let summary_request = |system: &str, keep_tail: usize| SummaryRequest {
        system: system.to_string(),
        tools: latest_tools.defs().to_vec(),
        keep_tail,
    };
    // ── ③ 压缩线：触线就压 ───────────────────────────────────────
    // 范围不用算：热区之前的内容就是这次要压掉的范围，热区边界就是边界。
    // 手段按"这段内容能不能机械归并"选：能（清单够小）就写一条机械压缩消息，
    // 不花模型调用；不能就把同一段交给 LLM 摘要。机械压缩只在过线时做——
    // 它改前缀，平时动它等于每轮都付一次缓存重建
    let hot_tokens = hot_window_tokens(cm.context_budget(), cm.policy().compact_threshold);
    let compact_line = compact_line_tokens(cm.context_budget(), cm.policy().compact_threshold);
    let mut mechanical_tried = false;
    let mut previous_estimate = None;
    // 摘要范围（保留尾部条数）：由热区定，机械清单与 LLM 摘要共用（触线且
    // 热区外有内容才会走到赋值之后的代码，无需初值）
    let mut keep_tail;
    let composition = loop {
        let composition =
            compose_current(cm, &inject, &system, &environment_section, &latest_tools)?;
        // 用 compose 冻结的估算，不再重算一遍——同一份条目、同一套算法，
        // 结果必然一致，循环里多算一次只是白费
        let estimated = composition.estimated_tokens;
        // 触发判据 = 用户看到的那个数（provider 校准后的占用）：provider 记的
        // token 常比本地估算多，只信估算会「显示 91%、压缩线 85% 却一次都没触发」
        let used = estimated.max(cm.context_used());
        if used <= compact_line {
            break composition;
        }
        // 范围 = 热区之前。热区盖满整段历史时没有范围可压
        let Some(plan) = masking::plan(cm.messages(), hot_tokens) else {
            tracing::warn!(
                estimated,
                budget = cm.context_budget(),
                "触线但热区外没有内容，本次不压缩"
            );
            break composition;
        };
        keep_tail = cm.messages().len().saturating_sub(plan.replaced);
        // 机械摘要够小就固化它：写一条压缩消息 + 边界，视图随之折叠
        if !mechanical_tried {
            mechanical_tried = true;
            let tail = estimate_tokens(&cm.messages()[plan.replaced..]);
            let digest = estimate_tokens(std::slice::from_ref(&Message::user(plan.digest.clone())));
            // 够不够小的判据：压完离压缩线还得差一个热区的余量——下一步再长
            // 一屏也不会立刻又触线。此前是「≤ 原来的 3/4」，那个比例与压缩线
            // 无关，压完可能仍贴着线，于是每一步都压一次、缓存每步失效
            if tail + digest + hot_tokens <= compact_line {
                let outcome = CompactOutcome {
                    summary: Message::user(plan.digest),
                    keep_tail,
                    base_len: cm.messages().len(),
                };
                tracing::info!(
                    folded_bytes = plan.folded_bytes,
                    replaced = plan.replaced,
                    "机械压缩：丢弃工具输出与推理，保留对话正文"
                );
                persist(HistoryWrite::Compact {
                    summary: outcome.summary.clone(),
                    replaced_messages: plan.replaced,
                })?;
                if cm.apply_compact_to_messages(&outcome) {
                    compacted = true;
                    continue;
                }
            }
        }
        // 机械手段不够：装得下窗口就挂后台摘要（本步照发，结果下一个 step
        // 边界接上）；只有装不下时才同步等一次。请求只挂在「不再同步压缩」
        // 的分支——同步成功后再消费旧请求等于对刚压完的视图白跑一次模型
        if used <= cm.context_budget() {
            cm.request_summary(summary_request(&system, keep_tail));
            break composition;
        }
        let Some(provider) = provider.as_ref() else {
            cm.request_summary(summary_request(&system, keep_tail));
            break composition;
        };
        if previous_estimate.is_some_and(|previous| estimated >= previous) {
            cm.request_summary(summary_request(&system, keep_tail));
            break composition;
        }

        if let Err(error) = cm
            .compact(
                provider.as_ref(),
                &persist,
                Some(&summary_request(&system, keep_tail)),
            )
            .await
        {
            // 自动压缩失败 = 本步继续用超窗上下文（下轮再试）；留痕，否则
            // 反复失败时上游只报「超窗」，看不出压缩一直没成功
            tracing::warn!(%error, "上下文压缩失败，本次组装放弃压缩");
            break composition;
        }
        compacted = true;
        // 压缩换掉了历史：前缀允许重建——指南换成最新工具集，与当前声明面一致
        cm.refresh_guide_tools(&latest_tools);
        system = super::system::assemble(
            &latest_tools,
            &agent_config.working_dir,
            agent_config.system_prompt_override.as_deref(),
            &folder_doc,
            agent_config.is_global,
        );
        previous_estimate = Some(estimated);
    };

    // ── ④ 计量：全量重估 + 分账；ModelContext 冻结本地估算 ─────
    let estimated = cm.usage_state_reestimate(&composition.entries);
    debug_assert_eq!(estimated, composition.estimated_tokens);
    // 本次应用过压缩才记录效果：仍超压缩线 = 压不动（+1 累计），
    // 达上限时 cm 内部置警告标记（loop 组装完这一段后取走并广播）
    if compacted {
        cm.record_compact_effect();
        // 压缩换掉了历史：前缀里那份环境基线描述的是压缩前那份对话，
        // 下次组装重建它（压缩是用户认可的「可以动前缀」时机）
        cm.mark_environment_stale();
    }
    Ok(composition)
}

fn compose_current(
    cm: &ContextManager,
    inject: &[Message],
    system: &str,
    runtime: &str,
    tool_set: &crate::agent::tools::AgentToolSet,
) -> Result<ModelContext, String> {
    let mut messages = cm.messages().to_vec();
    messages.extend(inject.iter().cloned());
    composer::compose(CompositionInput {
        messages,
        system: system.to_string(),
        runtime: runtime.to_string(),
        tool_set: tool_set.clone(),
        context_budget: cm.context_budget(),
    })
}

// ─── 测试 ─────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use async_trait::async_trait;
    use wem_protocol::agent::config::AgentConfig;
    use wem_protocol::agent::context::ContextPolicy;
    use wem_protocol::agent::context::UserContext;
    use wem_protocol::agent::message::{ContentBlock, ProviderMessage};

    use super::*;
    use crate::agent::ledger::PersistFn;
    use crate::agent::provider::{GenerationEventStream, Provider, ProviderError, ToolDef};
    use crate::agent::tools::{ToolRegistry, ToolRole};

    /// 压缩线与热区都由窗口推导（默认阈值 0.85）：100k → 线 85k、热区 15k
    const BUDGET: u32 = 100_000;

    /// 摘要用的 provider 替身：返回固定正文，记下被调用几次。
    /// 同步压缩每多转一圈就多一次模型调用，次数就是「循环了几圈」的证据
    struct MockProvider {
        calls: AtomicUsize,
        summary: String,
    }

    #[async_trait]
    impl Provider for MockProvider {
        async fn stream_generation(
            &self,
            _system: &str,
            _messages: &[ProviderMessage],
            _tools: &[ToolDef],
        ) -> Result<GenerationEventStream, ProviderError> {
            // 组装测试不产生模型流：这条路径只在真跑 loop 时用到
            unreachable!("组装测试不走流式生成")
        }

        async fn complete_generation(
            &self,
            _system: &str,
            _messages: &[ProviderMessage],
            _tools: &[ToolDef],
        ) -> Result<String, ProviderError> {
            let calls = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            // 上限只是刹车：没有闸门时循环会一直压下去，让它尽快失败，而不是跑几分钟
            if calls > 5 {
                return Err(ProviderError::StreamParse(
                    "摘要调用次数超出预期：压缩循环没有停".into(),
                ));
            }
            Ok(self.summary.clone())
        }
    }

    /// 非 ASCII 按 1 字 1 token 估算：中文串的字符数就是它的 token 数
    fn cjk(units: usize) -> String {
        "字".repeat(units)
    }

    /// 只有推理草稿的消息：机械压缩丢掉推理（prose 只取正文），
    /// 所以它属于「折得下去」的内容
    fn reasoning(units: usize) -> Message {
        Message::from_parts(
            MessageSender::new(MessageSender::ASSISTANT),
            MessageKind::Assistant,
            vec![ContentBlock::Thinking {
                text: cjk(units),
                signature: None,
            }],
        )
    }

    fn policy() -> ContextPolicy {
        ContextPolicy {
            // 环境采集要跑 git、读文件：这里只关心压缩循环
            include_environment: false,
            ..Default::default()
        }
    }

    /// 组装一个 Step，返回（压缩落账次数, 是否留下后台摘要请求）。
    /// 落账次数 = 这一步真的压了几次；后台摘要请求 = 循环把剩下的余量交给
    /// 下一步，而不是继续在本步里蛮干
    async fn assemble_step(
        cm: &mut ContextManager,
        provider: Option<Arc<dyn Provider>>,
    ) -> (usize, bool) {
        let compacts = Arc::new(Mutex::new(0usize));
        let counter = compacts.clone();
        let persist: PersistFn = Arc::new(move |write: HistoryWrite| {
            if matches!(write, HistoryWrite::Compact { .. }) {
                *counter.lock().unwrap_or_else(|e| e.into_inner()) += 1;
            }
            Ok(())
        });
        let config = AgentConfig {
            // 空目录即可：文件夹说明书读不到就当没有
            working_dir: std::env::temp_dir().join("wem-pipeline-compact-invariants"),
            ..Default::default()
        };
        let assembled = tokio::time::timeout(
            Duration::from_secs(20),
            cm.assemble(AssembleRequest {
                user_context: UserContext::default(),
                agent_config: config,
                tools: Arc::new(ToolRegistry::new()),
                tool_role: ToolRole::Main,
                provider,
                persist,
            }),
        )
        .await
        .expect("组装必须收敛：压缩循环没有进展就得停，否则这一步永远不会返回");
        assembled.expect("组装应成功");
        let compacts = *compacts.lock().unwrap_or_else(|e| e.into_inner());
        (compacts, cm.take_summary_request().is_some())
    }

    /// 不变式：同一个 Step 里机械压缩至多一次。
    ///
    /// 触线后机械折叠把长历史换成一条摘要，可「用户可见占用」在折叠那一刻
    /// 还挂在折叠前的估算上（锚点随折叠清掉，重估要等组装末尾），下一圈看
    /// 起来仍然超线。没有这道闸门，它会拿刚写好的摘要再折一次、再落一条
    /// 压缩记录——每一步重建一次前缀，缓存永远暖不回来
    #[tokio::test]
    async fn mechanical_compaction_runs_at_most_once_per_step() {
        let mut cm = ContextManager::with_max(policy(), BUDGET);
        // 80k 推理草稿（折得掉）+ 16k 正文尾部（落在热区里，保留）
        let mut messages: Vec<Message> = (0..4).map(|_| reasoning(20_000)).collect();
        messages.push(Message::user(cjk(8_000)));
        messages.push(Message::assistant(cjk(8_000)));
        cm.set_messages(messages);
        // 前提：估算越过压缩线、又没到窗口上限——第一圈会真的折叠一次，
        // 折完仍超线（占用还挂在折叠前的数上），第二圈正是闸门该起作用的地方
        assert!(cm.context_used() > compact_line_tokens(BUDGET, 0.85));
        assert!(cm.context_used() <= cm.context_budget());
        assert_eq!(hot_window_tokens(BUDGET, 0.85), 15_000, "热区由压缩线推导");

        let (compacts, summary_requested) = assemble_step(&mut cm, None).await;

        assert_eq!(compacts, 1, "同一步只该折叠一次");
        assert!(
            summary_requested,
            "折叠后仍超线：余量交给后台摘要，而不是再折一次"
        );
    }

    /// 不变式：估算不下降就停手（同一步不再付第二次摘要调用）。
    ///
    /// 摘要由模型二次生成，可能比被压掉的历史还长；这时再压一次只多付一次
    /// 模型调用、多重建一次前缀，体积还可能更大。判据只能是比较——本圈估算
    /// 比上一圈小才算有进展，估算是这条链路上唯一的进展证据
    #[tokio::test]
    async fn sync_compaction_stops_when_the_estimate_does_not_shrink() {
        let mut cm = ContextManager::with_max(policy(), BUDGET);
        // 120k 正文（机械压缩只丢工具输出与推理，正文丢不掉，只能交模型摘要）
        // + 16k 正文尾部（热区）
        let mut messages: Vec<Message> = (0..5)
            .map(|i| Message::user(format!("{}{i}", cjk(24_000))))
            .collect();
        messages.push(Message::user(cjk(8_000)));
        messages.push(Message::assistant(cjk(8_000)));
        cm.set_messages(messages);
        assert!(cm.context_used() > cm.context_budget(), "前提：窗口装不下");
        let provider = Arc::new(MockProvider {
            calls: AtomicUsize::new(0),
            // 摘要比原文还长：压完体积反而变大，第二圈必须收手
            summary: cjk(200_000),
        });

        let (compacts, summary_requested) = assemble_step(&mut cm, Some(provider.clone())).await;

        assert_eq!(
            provider.calls.load(Ordering::SeqCst),
            1,
            "估算没下降时不该再压第二次"
        );
        assert_eq!(compacts, 1, "同步压缩只落一次账");
        assert!(summary_requested, "余量交给后台摘要");
    }
}
