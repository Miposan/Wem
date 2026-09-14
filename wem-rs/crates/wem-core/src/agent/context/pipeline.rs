//! 组装管线 — 每次行动（loop）前的上下文组装
//!
//! 分层：① 静态基底（prompt 模板 + 工具说明 + 初始环境快照）
//!      ② 历史视图（session 派生缓存 + 环境变化 update 注入）
//!      ③ 预算预判（超阈值先压缩再组装——永远不带超限上下文调 LLM）
//!      ④ 计量（全量估算，返回快照）

use super::{AssembledContext, AssembleRequest, ContextManager};
use crate::agent::session::events::SessionEvent;

pub(crate) async fn assemble(cm: &mut ContextManager, req: AssembleRequest<'_>) -> AssembledContext {
    let AssembleRequest {
        session,
        user_msg: _,
        actor: _,
        user_context,
        agent_config,
        tools,
        provider,
        model,
        persist,
    } = req;

    // ── ③ 预算预判：估算超阈值 → 先压缩（boundary 追加 + 视图刷新）──────
    loop {
        let estimated = {
            let r = session.lock().await;
            super::estimate_tokens(&r.messages)
        };
        let threshold = (cm.max_context_tokens() as f32 * cm.policy().compact_threshold) as u32;
        if estimated <= threshold {
            break;
        }
        let (session_id, before) = {
            let r = session.lock().await;
            (r.id.clone(), r.messages.len())
        };
        // 自动压缩失败（消息太少/摘要失败/超时）：保持现状，带现状走——
        // 下面的 after >= before 检查兜底防死循环
        let _ = cm.compact(&session, &session_id, crate::agent::session::MAIN_ACTOR, provider.as_ref(), &model, &persist).await;
        let after = session.lock().await.messages.len();
        if after >= before {
            break; // 压缩无进展（消息太少/摘要失败）：带现状走，避免死循环
        }
    }

    // ── ①② 环境层 + 历史视图 ────────────────────────────────────────
    // 环境：首次组装 → 快照进 system 静态尾部（缓存友好）；
    // 变化 → <environment-update> 消息追加进会话流（受控，actor=system）
    let mut environment_section = String::new();
    let mut update_msg: Option<wem_protocol::message::Message> = None;
    if cm.policy().include_environment {
        let env = super::collect_environment(&agent_config.working_dir, &user_context).await;
        if !cm.has_environment_baseline() {
            environment_section = format!("\n\n{}", env.initial_section());
        } else if let Some(update) = cm.diff_environment(&env) {
            let session_id = session.lock().await.id.clone();
            let msg = wem_protocol::message::Message::user(update);
            persist(&session_id, "system", SessionEvent::Message { message: msg.clone() });
            update_msg = Some(msg);
        }
    }

    // 历史视图：session 派生缓存（触发消息已由 loop 追加进流与缓存）
    let mut messages = session.lock().await.messages.clone();
    if let Some(update) = update_msg {
        // update 已持久化进流（下次派生自然包含）；本次视图尾部补入让模型立即感知
        messages.push(update);
    }

    // 组装出口验证（作用于发送视图，不改派生缓存）：截断超长 tool_result +
    // 配对保证（孤儿 tool_use 一律移除，不组装出 Anthropic 端点 400 的请求）
    super::validate::truncate_tool_results(&mut messages, cm.max_context_tokens());
    super::validate::ensure_tool_pairing(&mut messages);

    // system：静态模板（override 或默认结构）+ 初始环境段
    // （user_context 的文档部分已并入环境层，不再单独拼段）
    let system = super::system::assemble(
        &agent_config.allowed_tools,
        &tools,
        &agent_config.working_dir,
        agent_config.system_prompt_override.as_deref(),
        &environment_section,
        agent_config.is_global,
    );

    // 工具定义（能力随白名单；token 上与上下文同窗口结算）
    let tool_defs = tools.tool_defs(&agent_config.allowed_tools);

    // ── ④ 计量：全量重估 ────────────────────────────────────────────
    cm.usage_state_reestimate(&messages, &system);
    let usage = cm.snapshot();

    AssembledContext {
        system,
        messages,
        tool_defs,
        usage,
    }
}
