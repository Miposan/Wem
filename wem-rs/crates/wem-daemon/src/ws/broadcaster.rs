//! 知识库变更广播：工作空间里发生的事 → 发给全部连接的 notification。
//!
//! 变更只有一个来源，就是知识库（crate::knowledge）：接口处理完一次改动会发一条，
//! 监听扫出磁盘上的变化也会发一条。这里只做转发，不自己判断什么变了。

use std::sync::Arc;

use dashmap::DashMap;
use serde_json::json;

use wem_protocol::rpc::notifications;

use super::handler::{WsSink, notify};
use crate::knowledge::{Knowledge, KnowledgeEvent};

/// 订阅知识库的变更，广播给所有活跃的连接（daemon 启动时启动一次）。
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
                            json!({ "workspace": workspace, "doc_id": doc_id }),
                        )
                        .await;
                    }
                    KnowledgeEvent::Deleted { workspace, doc_id } => {
                        broadcast(
                            &connections,
                            notifications::DOCUMENT_DELETED,
                            json!({ "workspace": workspace, "doc_id": doc_id }),
                        )
                        .await;
                    }
                    KnowledgeEvent::WorkspacesChanged => {
                        broadcast(&connections, notifications::WORKSPACES_CHANGED, json!({})).await;
                    }
                },
                // 落后是丢帧，不是关闭。丢掉的那几条只是说「这篇变了」，界面重新拉一次就对；
                // 但循环必须活着，退出会让知识库的推送在 daemon 的余生里静默消失
                Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, "知识库广播落后，丢弃部分帧后继续");
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

/// 广播 notification 给所有连接（先收集全部 sink 的副本，不拿着注册表的读锁去等写入）。
async fn broadcast(connections: &DashMap<usize, WsSink>, method: &str, params: serde_json::Value) {
    let sinks: Vec<WsSink> = connections
        .iter()
        .map(|entry| entry.value().clone())
        .collect();
    for sink in &sinks {
        let _ = notify(sink, method, &params).await;
    }
}
