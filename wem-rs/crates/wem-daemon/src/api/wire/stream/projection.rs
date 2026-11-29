//! 事件投影：内核与知识库里的东西换成线上的通知形状，外加知识库变更的全连接广播。

use std::sync::Arc;

use dashmap::DashMap;
use serde_json::json;
use tokio::sync::broadcast;

use wem_agent::agent::SessionRegistry;
use wem_agent::agent::event_stream::SequencedUpdate;
use wem_agent::agent::events::{AgentUpdate, LoopPhase};
use wem_agent::agent::question::Question;
use wem_protocol::wire::agent::event::{
    AgentEvent, AgentStreamEvent, Phase, QuestionOption, UsageReport, UserQuestion,
};
use wem_protocol::wire::agent::session::AgentErrorNotification;
use wem_protocol::wire::knowledge::DocumentChangeNotification;
use wem_protocol::wire::rpc::notifications;
use wem_provider::Usage;

use super::sink::{SendOutcome, WsSink, notify};
use crate::api::wire::projection::kind_view;
use crate::knowledge::{Knowledge, KnowledgeEvent};

// ─── 单条通知的形状 ─────────────────────────────────────────────

/// 这一轮出了问题（启动失败、事件流落后）都经 agent.error 回给客户端
pub(crate) async fn notify_agent_error(
    sink: &WsSink,
    session_id: &str,
    error: String,
) -> SendOutcome {
    notify(
        sink,
        notifications::AGENT_ERROR,
        &AgentErrorNotification {
            session_id: session_id.to_string(),
            error,
        },
    )
    .await
}

/// 推一条当前会话元数据（全量投影：名册 + 队列 + 工具面代际）。
/// 返回 false = 连接已断，转发任务该退出
pub(crate) async fn push_metadata(
    sessions: &SessionRegistry,
    session_id: &str,
    sink: &WsSink,
) -> bool {
    let Some(session) = sessions.get_session(session_id) else {
        // 会话已不在内存：没有可推的内容，订阅继续等着（它可能被重新装载）
        return true;
    };
    let notification = session.metadata().await;
    !matches!(
        notify(sink, notifications::SESSION_METADATA, &notification).await,
        SendOutcome::Closed
    )
}

// ─── 内核事件 ───────────────────────────────────────────────────

/// 流上的一条内核更新 → 线上的一帧：身份与序号原样带走，事件本体走 agent_event
pub(crate) fn agent_stream_event(event: &SequencedUpdate) -> AgentStreamEvent {
    AgentStreamEvent {
        session_id: event.session_id.clone(),
        agent_id: event.agent_id.clone(),
        epoch: event.epoch.clone(),
        seq: event.seq,
        event: agent_event(&event.update),
    }
}

/// 内核事件 → 接口事件：十六档一一对应，逐字段构造（不写 ..）。内核加一种更新、
/// 或给某个变体加字段，这里先编译不过，逼着一起决定线上要不要跟着变
pub(crate) fn agent_event(update: &AgentUpdate) -> AgentEvent {
    match update {
        AgentUpdate::TextDelta { text } => AgentEvent::TextDelta { text: text.clone() },
        AgentUpdate::ThinkingDelta { text } => AgentEvent::ThinkingDelta { text: text.clone() },
        AgentUpdate::InputQueued {
            id,
            text,
            source,
            delivery,
        } => AgentEvent::InputQueued {
            id: id.clone(),
            text: text.clone(),
            source: source.clone(),
            delivery: *delivery,
        },
        AgentUpdate::InputClaimed { id, source } => AgentEvent::InputClaimed {
            id: id.clone(),
            source: source.clone(),
        },
        AgentUpdate::ToolCallBegin { id, name, args } => AgentEvent::ToolCallBegin {
            id: id.clone(),
            name: name.clone(),
            args: args.clone(),
        },
        AgentUpdate::ToolProgress { call_id, text } => AgentEvent::ToolProgress {
            call_id: call_id.clone(),
            text: text.clone(),
        },
        AgentUpdate::ToolCallEnd {
            id,
            result_summary,
            summary,
            is_error,
        } => AgentEvent::ToolCallEnd {
            id: id.clone(),
            result_summary: result_summary.clone(),
            summary: summary.clone(),
            is_error: *is_error,
        },
        AgentUpdate::PermissionRequired {
            approval_id,
            tool_name,
            args,
            message,
            reason,
            suggestions,
        } => AgentEvent::PermissionRequired {
            approval_id: approval_id.clone(),
            tool_name: tool_name.clone(),
            args: args.clone(),
            message: message.clone(),
            reason: reason.clone(),
            suggestions: suggestions.clone(),
        },
        // 线上用 0 表示「不限圈数」：循环不设步数上限这件事，走这个既有约定出去
        AgentUpdate::StepProgress { step } => AgentEvent::StepProgress {
            step: *step,
            max_steps: 0,
        },
        AgentUpdate::PhaseChanged { phase } => AgentEvent::PhaseChanged {
            phase: phase_view(*phase),
        },
        AgentUpdate::Usage {
            context_used,
            context_max,
            compact,
            by_kind,
            report,
        } => AgentEvent::Usage {
            context_used: *context_used,
            context_max: *context_max,
            compact: *compact,
            by_kind: by_kind
                .iter()
                .map(|(kind, tokens)| (kind_view(*kind), *tokens))
                .collect(),
            report: report.as_ref().map(usage_report),
        },
        AgentUpdate::SystemNotice { text } => AgentEvent::SystemNotice { text: text.clone() },
        AgentUpdate::UserQuestionRequired {
            questions,
            auto_resolution_ms,
        } => AgentEvent::UserQuestionRequired {
            questions: questions.iter().map(user_question_view).collect(),
            auto_resolution_ms: *auto_resolution_ms,
        },
        AgentUpdate::LoopEnd => AgentEvent::LoopEnd,
        AgentUpdate::RunSettled { outcome } => AgentEvent::RunSettled { outcome: *outcome },
        AgentUpdate::Error { message } => AgentEvent::Error {
            message: message.clone(),
        },
    }
}

/// 循环阶段 → 线上阶段：七档一一对应
fn phase_view(phase: LoopPhase) -> Phase {
    match phase {
        LoopPhase::Initializing => Phase::Initializing,
        LoopPhase::PreparingStep => Phase::PreparingStep,
        LoopPhase::GeneratingModel => Phase::GeneratingModel,
        LoopPhase::ExecutingTools => Phase::ExecutingTools,
        LoopPhase::Completed => Phase::Completed,
        LoopPhase::Cancelled => Phase::Cancelled,
        LoopPhase::Failed => Phase::Failed,
    }
}

fn user_question_view(question: &Question) -> UserQuestion {
    UserQuestion {
        id: question.id.clone(),
        header: question.header.clone(),
        question: question.question.clone(),
        detail: question.detail.clone(),
        options: question
            .options
            .iter()
            .map(|option| QuestionOption {
                label: option.label.clone(),
                description: option.description.clone(),
            })
            .collect(),
        multi_select: question.multi_select,
    }
}

/// 服务商上报 → 线上形状。两套类型各自独立：provider 决定报什么字段，接口层
/// 决定线上叫什么名字，翻译只在这一处发生。穷尽解构（不带 ..）：provider 加
/// 字段时这里编译不过，逼着一起决定线上要不要跟着加
fn usage_report(usage: &Usage) -> UsageReport {
    let Usage {
        input_tokens,
        output_tokens,
        cached_input_tokens,
        cache_creation_input_tokens,
    } = *usage;
    UsageReport {
        input_tokens,
        output_tokens,
        cached_input_tokens,
        cache_creation_input_tokens,
    }
}

// ─── 知识库变更广播 ─────────────────────────────────────────────

/// 订阅知识库的变更，广播给所有活跃的连接（daemon 启动时启动一次）。
/// 变更只有一个来源，就是知识库（crate::knowledge）：接口处理完一次改动会发一条，
/// 监听扫出磁盘上的变化也会发一条。这里只做转发，不自己判断什么变了。
pub(crate) fn spawn_knowledge_broadcaster(
    knowledge: Arc<Knowledge>,
    connections: Arc<DashMap<usize, WsSink>>,
) {
    tokio::spawn(async move {
        let mut rx = knowledge.subscribe();
        loop {
            match rx.recv().await {
                Ok(event) => match event {
                    KnowledgeEvent::Changed { workspace, doc_id } => {
                        broadcast(
                            &connections,
                            notifications::DOCUMENT_CHANGED,
                            &DocumentChangeNotification { workspace, doc_id },
                        )
                        .await;
                    }
                    KnowledgeEvent::Deleted { workspace, doc_id } => {
                        broadcast(
                            &connections,
                            notifications::DOCUMENT_DELETED,
                            &DocumentChangeNotification { workspace, doc_id },
                        )
                        .await;
                    }
                    KnowledgeEvent::WorkspacesChanged => {
                        // 空载荷：没有字段可漂移，界面收到就重列一遍工作空间
                        broadcast(&connections, notifications::WORKSPACES_CHANGED, &json!({}))
                            .await;
                    }
                },
                // 落后是丢帧，不是关闭。丢掉的那几条只是说「这篇变了」，界面重新拉一次就对；
                // 但循环必须活着，退出会让知识库的推送在 daemon 的余生里静默消失
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, "知识库广播落后，丢弃部分帧后继续");
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

/// 广播 notification 给所有连接（先收集全部 sink 的副本，不拿着注册表的读锁去等写入）。
async fn broadcast<T: serde::Serialize>(
    connections: &DashMap<usize, WsSink>,
    method: &str,
    params: &T,
) {
    let sinks: Vec<WsSink> = connections
        .iter()
        .map(|entry| entry.value().clone())
        .collect();
    for sink in &sinks {
        let _ = notify(sink, method, params).await;
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::mpsc;
    use wem_agent::agent::SessionRegistry;

    use super::{agent_event, usage_report};
    use wem_agent::agent::events::{AgentUpdate, LoopPhase};
    use wem_agent::agent::ledger::MessageKind;
    use wem_agent::agent::question::{Question, QuestionOption};
    use wem_protocol::wire::agent::event::AgentEvent;
    use wem_provider::Usage;

    /// 线上字段名与形状是前端约定：投影之后一个不多一个不少
    #[test]
    fn usage_projection_keeps_the_wire_field_names() {
        let usage = Usage {
            input_tokens: 1_200,
            output_tokens: 300,
            cached_input_tokens: 1_000,
            cache_creation_input_tokens: 40,
        };

        assert_eq!(
            serde_json::to_value(usage_report(&usage)).unwrap(),
            serde_json::json!({
                "input_tokens": 1_200,
                "output_tokens": 300,
                "cached_input_tokens": 1_000,
                "cache_creation_input_tokens": 40,
            })
        );
    }

    /// 用量事件整帧的形状：分账的种类翻成线上那一档，回报缺省时键不出现
    #[test]
    fn usage_event_projects_kinds_and_omits_a_missing_report() {
        let event = agent_event(&AgentUpdate::Usage {
            context_used: 1_000,
            context_max: 2_000,
            compact: Default::default(),
            by_kind: vec![(MessageKind::Notice, 40), (MessageKind::User, 10)],
            report: None,
        });

        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["type"], "usage");
        assert_eq!(json["context_used"], 1_000);
        assert_eq!(
            json["by_kind"],
            serde_json::json!([["notice", 40], ["user", 10]])
        );
        assert!(json.get("report").is_none(), "{json}");
    }

    /// 提问、阶段、进度三档的线上形状：字段名与取值都照旧
    #[test]
    fn question_phase_and_step_keep_their_wire_shape() {
        let question = Question {
            id: "scope".into(),
            header: "范围".into(),
            question: "改哪一层？".into(),
            detail: None,
            options: vec![QuestionOption {
                label: "内核".into(),
                description: "先动内核".into(),
            }],
            multi_select: false,
        };

        let asked = serde_json::to_value(agent_event(&AgentUpdate::UserQuestionRequired {
            questions: vec![question],
            auto_resolution_ms: Some(60_000),
        }))
        .unwrap();
        assert_eq!(asked["type"], "user_question_required");
        assert_eq!(asked["questions"][0]["id"], "scope");
        assert_eq!(asked["questions"][0]["options"][0]["label"], "内核");
        assert_eq!(asked["auto_resolution_ms"], 60_000);

        let phase = serde_json::to_value(agent_event(&AgentUpdate::PhaseChanged {
            phase: LoopPhase::GeneratingModel,
        }))
        .unwrap();
        assert_eq!(phase["phase"], "streaming_model", "线上叫法照旧");

        let step =
            serde_json::to_value(agent_event(&AgentUpdate::StepProgress { step: 3 })).unwrap();
        assert_eq!(step["max_steps"], 0, "0 = 不限圈数");

        assert!(matches!(
            agent_event(&AgentUpdate::LoopEnd),
            AgentEvent::LoopEnd
        ));
    }

    /// 名册落后时的补偿是「重推全量」：客户端收到的是完整投影，不是增量
    #[tokio::test]
    async fn metadata_push_is_full_projection() {
        let sessions = SessionRegistry::new();
        let session_id = sessions
            .create_session(wem_protocol::wire::agent::config::AgentConfig::default())
            .expect("建会话");
        let (sink, mut outbox) = mpsc::channel(4);
        assert!(
            super::push_metadata(&sessions, &session_id, &sink).await,
            "推送应成功"
        );

        let frame = outbox.recv().await.expect("应有一帧");
        let text = match frame {
            axum::extract::ws::Message::Text(text) => text.to_string(),
            _ => panic!("应为文本帧"),
        };
        let value: serde_json::Value = serde_json::from_str(&text).expect("JSON 帧");
        assert_eq!(
            value["method"],
            wem_protocol::wire::rpc::notifications::SESSION_METADATA
        );
        let notification: wem_protocol::wire::agent::session::SessionMetadataNotification =
            serde_json::from_value(value["params"].clone()).expect("元数据可解码");
        assert_eq!(notification.session_id, session_id);
        assert!(
            !notification.roster.main_agent.id.is_empty(),
            "全量含主 agent 行"
        );
    }
}
