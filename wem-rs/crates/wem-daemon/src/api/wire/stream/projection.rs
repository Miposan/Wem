//! 事件投影：内核与知识库里的东西换成线上的通知形状，外加知识库变更的全连接广播。

use std::sync::Arc;

use dashmap::DashMap;
use serde_json::json;
use tokio::sync::broadcast;

use wem_agent::agent::SessionRegistry;
use wem_protocol::wire::agent::session::AgentErrorNotification;
use wem_protocol::wire::knowledge::DocumentChangeNotification;
use wem_protocol::wire::rpc::notifications;

use super::sink::{SendOutcome, WsSink, notify};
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
