//! 组装管线 — 每个 step 前的上下文组装
//!
//! 分层：⓪ step 边界应用（后台压缩就绪结果）
//!      ① 静态基底（prompt 模板 + 工具说明 + 初始环境快照）
//!      ② 注入区（环境更新 / hook——状态类信息，不落流，现采现合）
//!      ③ 预算预判（hard 线同步兜底压缩——永远不带超限上下文调 LLM）
//!      ④ 计量（全量重估 + 按来源分账）
//!
//! 内存上下文（cm.context）是治理对象，全程带来源操作；
//! 出口投影剥掉来源，Vec<Message> 给模型。

use wem_protocol::context::ViewedMessage;
use wem_protocol::message::Message;
use wem_protocol::session::MessageSource;

use super::{AssembledContext, AssembleRequest, ContextManager};
use crate::agent::sessions::events::SessionEvent;
use crate::agent::sessions::MAIN_ACTOR;

pub(crate) async fn assemble(cm: &mut ContextManager, req: AssembleRequest) -> AssembledContext {
    let AssembleRequest {
        user_context,
        agent_config,
        tools,
        provider,
        model,
        persist,
    } = req;

    // ── ⓪ step 边界应用：后台压缩的就绪结果 ──────────────────────
    // 摘要完成于任意时刻，但落 boundary + 折叠必须等配对完整的安全边界
    // （step 开始处：工具结果全就位后）——这就是「无感替换」的应用点。
    // 过期结果（快照后发生过其他折叠）应用会被守卫拒绝，只记日志
    let mut compact_applied = false;
    if let Some(outcome) = cm.take_pending_compact() {
        if cm.apply_compact_to_context(&outcome) {
            persist(MAIN_ACTOR, SessionEvent::CompactBoundary {
                agent_id: None,
                summary: outcome.summary.clone(),
                retained_tail: outcome.retained_tail.clone(),
            });
            compact_applied = true;
        } else {
            tracing::warn!(
                base_len = outcome.base_len,
                "后台压缩结果已过期（期间发生过其他折叠），丢弃"
            );
        }
    }

    // ── ⓪′ 排干忙时排队的通知 ────────────────────────────────────
    // 忙时到达的通知进了队列（push_pending_notice：直接 append 会插进
    // tool_use 与 tool_result 之间破坏配对）；step 边界天然配对完整，
    // 与压缩应用同一个安全点，在这里落位
    let drained_notices = cm.take_pending_notices();
    if !drained_notices.is_empty() {
        for v in drained_notices {
            cm.append_message(v.message, v.source);
        }
    }

    // ── ③ 预算预判（hard 线同步兜底）：估算超阈值 → 先压再组 ──────
    // 压缩需要 provider；模型未注册（None）时跳过压缩，其余照常组装
    if let Some(provider) = provider.as_ref() {
        loop {
            let estimated: u32 = cm.context().iter().map(|v| super::estimate_tokens(std::slice::from_ref(&v.message))).sum();
            let threshold = (cm.max_context_tokens() as f32 * cm.policy().compact_threshold) as u32;
            if estimated <= threshold {
                break;
            }
            let before = cm.context().len();
            // 压缩失败（消息太少/摘要失败/超时）：保持现状带现状走——
            // 下面的 after >= before 检查兜底防死循环
            let _ = cm.compact(MAIN_ACTOR, provider.as_ref(), &model, &persist).await;
            if cm.context().len() >= before {
                break; // 压缩无进展：带现状走，避免死循环
            }
        }
    }

    // ── ①② 环境层 + 注入区 ────────────────────────────────────────
    // 环境：首次组装 → 快照进 system 静态尾部（缓存友好）；
    // 变化 → 注入区（ViewedMessage{source:Environment}，不落流——
    // 环境是当前状态不是历史事实，旧值没有理由占账本）
    let mut environment_section = String::new();
    let mut inject: Vec<ViewedMessage> = Vec::new();
    if cm.policy().include_environment {
        let env = super::collect_environment(&agent_config.working_dir, &user_context).await;
        match cm.observe_environment(&env) {
            super::EnvironmentDelta::First => {
                environment_section = format!("\n\n{}", env.initial_section());
            }
            super::EnvironmentDelta::Changed(update) => {
                inject.push(ViewedMessage::new(
                    Message::user(update),
                    Some(MessageSource::Environment),
                ));
            }
            super::EnvironmentDelta::Unchanged => {}
        }
    }

    // ── 组装视图：内存上下文 + 注入区（全程带来源）─────────────────
    let mut viewed: Vec<ViewedMessage> = cm.context().to_vec();
    viewed.extend(inject);

    // 组装出口验证（作用于发送视图，不改内存上下文）：截断超长
    // tool_result（只动 ToolResult 来源）+ 配对保证（孤儿 tool_use 一律移除）
    super::validate::truncate_tool_results(&mut viewed, cm.max_context_tokens());
    super::validate::ensure_tool_pairing(&mut viewed);

    // system：静态模板（override 或默认结构）+ 项目说明书 + 初始环境段。
    // 说明书首个 step 加载一次（cm 内缓存），之后零 IO
    let project_doc = cm.project_doc(&agent_config.working_dir).await.to_string();
    let system = super::system::assemble(
        &agent_config.allowed_tools,
        &tools,
        &agent_config.working_dir,
        agent_config.system_prompt_override.as_deref(),
        &project_doc,
        &environment_section,
        agent_config.is_global,
    );

    // 工具定义（能力随白名单；token 上与上下文同窗口结算）
    let tool_defs = tools.tool_defs(&agent_config.allowed_tools);

    // ── ④ 计量：全量重估 + 分账；出口投影剥掉来源 ─────────────────
    cm.usage_state_reestimate(&viewed, &system);
    // 本次应用过压缩才记录效果：仍超 soft 线 = 压不动（+1 累计），
    // 达上限时 cm 内部置警告标记（loop 组装完这一段后取走并广播）
    if compact_applied {
        cm.record_compact_effect();
    }
    let messages: Vec<Message> = viewed.into_iter().map(|v| v.message).collect();

    AssembledContext {
        system,
        messages,
        tool_defs,
    }
}
