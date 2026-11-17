//! 组装管线 — 每个 Step 前处理有状态和异步的准备工作
//!
//! 顺序：⓪ Step 边界应用（后台压缩就绪结果）
//!      ① 采集环境、加载说明书、解析工具、组装 System
//!      ② 纯组装有序 ContextEntry，并对完整输入做预算预判
//!      ③ 超 hard 线时同步压缩消息，再重新组装
//!      ④ 全量计量与压缩效果记录
//!
//! MessageView 保存有效消息；pipeline 与 composer 产出冻结的 ModelContext；
//! Provider 客户端只消费这份冻结产物。

use wem_protocol::message::{Message, MessageKind, MessageSender};

use super::composer::{self, CompositionInput};
use super::manager::ContextPreview;
use super::{AssembleRequest, ContextManager, ModelContext, PreviewRequest};
use crate::agent::sessions::history::HistoryWrite;

pub(super) async fn preview(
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
            super::collect_environment(&agent_config.working_dir, &user_context, cm.agent_roster())
                .await;
        match cm.environment_delta_for_preview(&env) {
            super::EnvironmentDelta::First => {
                environment_section = format!("\n\n{}", env.initial_section());
            }
            super::EnvironmentDelta::Changed(update) => {
                inject.push(Message::from_parts(
                    MessageSender::new(MessageSender::ENVIRONMENT),
                    MessageKind::Environment,
                    vec![wem_protocol::message::ContentBlock::Text { text: update }],
                ));
            }
            super::EnvironmentDelta::Unchanged => {}
        }
    }

    let mut candidate_messages = cm.messages().to_vec();
    candidate_messages.extend(inject);
    let project_doc = match cm.cached_project_doc() {
        Some(document) => document.to_string(),
        None => super::project_doc::load(&agent_config.working_dir).await,
    };
    let latest_tools = crate::agent::tools::AgentToolSet::resolve(
        &tools,
        tool_role,
        &agent_config.allowed_tools,
        &agent_config.enabled_apps,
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
        &project_doc,
        agent_config.is_global,
    );
    let composition = composer::compose(CompositionInput {
        messages: candidate_messages,
        system,
        runtime: environment_section,
        tool_set: latest_tools,
        context_budget,
        // 预览是只读快照：不跑第 1 层折叠（折叠是组装时的压力应对动作）
        mask_hot_tokens: None,
    })?;
    let usage = cm.preview_usage(
        &composition.context.entries,
        context_budget,
        preview_policy.tool_schema_budget,
    );
    Ok(ContextPreview {
        context: composition.context,
        usage,
    })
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
                retained_tail: outcome.retained_tail.clone(),
                base_len: outcome.base_len,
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
            super::collect_environment(&agent_config.working_dir, &user_context, cm.agent_roster())
                .await;
        match cm.observe_environment(&env) {
            super::EnvironmentDelta::First => {
                environment_section = format!("\n\n{}", env.initial_section());
            }
            super::EnvironmentDelta::Changed(update) => {
                inject.push(Message::from_parts(
                    MessageSender::new(MessageSender::ENVIRONMENT),
                    MessageKind::Environment,
                    vec![wem_protocol::message::ContentBlock::Text { text: update }],
                ));
            }
            super::EnvironmentDelta::Unchanged => {}
        }
    }

    // system：静态模板（override 或默认结构）+ 项目说明书 + 初始环境段。
    // 说明书首个 step 加载一次（cm 内缓存），之后零 IO
    let project_doc = cm.project_doc(&agent_config.working_dir).await.to_string();
    let latest_tools = crate::agent::tools::AgentToolSet::resolve(
        &tools,
        tool_role,
        &agent_config.allowed_tools,
        &agent_config.enabled_apps,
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
        &project_doc,
        agent_config.is_global,
    );

    // ── ③ 预算预判：先做不花模型的减法，压不够才起摘要 ────────────
    // 第 1 层（折叠热区外的旧工具结果）只在过 hard 线时启用：它改前缀，
    // 平时动它等于每轮都付一次缓存重建
    let hot_tokens = super::unit::tail_token_target(cm.context_budget());
    let mut mask_hot_tokens: Option<u32> = None;
    let mut previous_estimate = None;
    let composition = loop {
        let composition = compose_current(
            cm,
            &inject,
            &system,
            &environment_section,
            &latest_tools,
            mask_hot_tokens,
        )?;
        let estimated = super::usage::estimate_entries(&composition.entries);
        let threshold = (cm.context_budget() as f32 * cm.policy().compact_threshold) as u32;
        if estimated <= threshold {
            break composition;
        }
        // 第 1 层：折叠热区外的旧工具结果，不花模型调用。做一次再看是否还超线
        if mask_hot_tokens.is_none() {
            mask_hot_tokens = Some(hot_tokens);
            continue;
        }
        let Some(provider) = provider.as_ref() else {
            break composition;
        };
        if previous_estimate.is_some_and(|previous| estimated >= previous) {
            break composition;
        }

        if let Err(error) = cm.compact(provider.as_ref(), &persist).await {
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
            &project_doc,
            agent_config.is_global,
        );
        previous_estimate = Some(estimated);
    };

    // ── ⑤ 计量：全量重估 + 分账；ModelContext 冻结本地估算 ─────
    let estimated = cm.usage_state_reestimate(&composition.entries);
    debug_assert_eq!(estimated, composition.estimated_tokens);
    // 本次应用过压缩才记录效果：仍超 soft 线 = 压不动（+1 累计），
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
    mask_hot_tokens: Option<u32>,
) -> Result<ModelContext, String> {
    let mut messages = cm.messages().to_vec();
    messages.extend(inject.iter().cloned());
    composer::compose(CompositionInput {
        messages,
        system: system.to_string(),
        runtime: runtime.to_string(),
        tool_set: tool_set.clone(),
        context_budget: cm.context_budget(),
        mask_hot_tokens,
    })
    .map(|output| output.context)
}
