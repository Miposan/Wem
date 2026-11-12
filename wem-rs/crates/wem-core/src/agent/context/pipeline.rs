//! 组装管线 — 每个 Step 前处理有状态和异步的准备工作
//!
//! 顺序：⓪ Step 边界应用（后台压缩就绪结果）
//!      ① 静态基底（prompt 模板 + 工具说明 + 初始环境快照）
//!      ② 注入区（环境更新 / hook——状态类信息，不写日志，现采现合）
//!      ③ 预算预判（hard 线同步兜底压缩——永远不带超限上下文调 LLM）
//!      ④ 纯组装（出口验证、token 估算、协议消息投影）
//!      ⑤ 计量（全量重估 + 按来源分账）
//!
//! ContextWindow 保存带来源的工作消息；Composer 产出冻结的
//! AssembledContext；Provider 客户端只消费这份冻结产物。

use wem_protocol::message::{Message, MessageKind, MessageSender};

use super::composer::{self, CompositionInput};
use super::{AssembleRequest, AssembledContext, ContextManager};
use crate::agent::sessions::history::HistoryWrite;

pub(crate) async fn assemble(
    cm: &mut ContextManager,
    req: AssembleRequest,
) -> Result<AssembledContext, String> {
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
    let mut compact_applied = false;
    if let Some(outcome) = cm.take_pending_compact() {
        if outcome.base_len > cm.window().len() {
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
            if !cm.apply_compact_to_window(&outcome) {
                return Err("压缩结果在写入账本后失效".to_string());
            }
            compact_applied = true;
        }
    }

    // ── ③ 预算预判（hard 线同步兜底）：估算超阈值 → 先压再组 ──────
    // 压缩需要 provider；模型未注册（None）时跳过压缩，其余照常组装
    if let Some(provider) = provider.as_ref() {
        loop {
            let estimated: u32 = cm
                .window()
                .iter()
                .map(|m| super::estimate_tokens(std::slice::from_ref(m)))
                .sum();
            let threshold = (cm.max_context_tokens() as f32 * cm.policy().compact_threshold) as u32;
            if estimated <= threshold {
                break;
            }
            let before = cm.window().len();
            // 压缩失败（消息太少/摘要失败/超时）：保持现状带现状走——
            // 下面的 after >= before 检查兜底防死循环
            let _ = cm.compact(provider.as_ref(), &persist).await;
            if cm.window().len() >= before {
                break; // 压缩无进展：带现状走，避免死循环
            }
        }
    }

    // ── ①② 环境层 + 注入区 ────────────────────────────────────────
    // 环境：首次组装 → 快照进 system 静态尾部（缓存友好）；
    // 变化 → 注入区（MessageKind::Environment，不写日志——
    // 环境是当前状态不是历史事实，旧值没有理由占账本）
    let mut environment_section = String::new();
    let mut inject: Vec<Message> = Vec::new();
    if cm.policy().include_environment {
        let env = super::collect_environment(&agent_config.working_dir, &user_context).await;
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

    // ── 候选消息：ContextWindow + 注入区（全程带来源）───────────────
    let mut candidate_messages: Vec<Message> = cm.window().to_vec();
    candidate_messages.extend(inject);

    // system：静态模板（override 或默认结构）+ 项目说明书 + 初始环境段。
    // 说明书首个 step 加载一次（cm 内缓存），之后零 IO
    let project_doc = cm.project_doc(&agent_config.working_dir).await.to_string();
    let tool_set =
        crate::agent::tools::AgentToolSet::resolve(&tools, tool_role, &agent_config.allowed_tools);
    let system = super::system::assemble(
        &tool_set,
        &agent_config.working_dir,
        agent_config.system_prompt_override.as_deref(),
        &project_doc,
        &environment_section,
        agent_config.is_global,
    );

    let composition = composer::compose(CompositionInput {
        messages: candidate_messages,
        system,
        tool_set,
        max_context_tokens: cm.max_context_tokens(),
    });

    // ── ⑤ 计量：全量重估 + 分账；AssembledContext 冻结本地估算 ─────
    let estimated = cm.usage_state_reestimate(&composition.messages, &composition.context.system);
    debug_assert_eq!(estimated, composition.context.estimated_tokens);
    // 本次应用过压缩才记录效果：仍超 soft 线 = 压不动（+1 累计），
    // 达上限时 cm 内部置警告标记（loop 组装完这一段后取走并广播）
    if compact_applied {
        cm.record_compact_effect();
    }
    Ok(composition.context)
}
