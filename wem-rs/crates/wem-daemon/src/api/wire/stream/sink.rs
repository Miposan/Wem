//! 一条连接的发送队列：有界 mpsc + 独占 socket 的 writer 任务，队列满时等待而不丢帧。

use axum::extract::ws::{Message, WebSocket};
use futures::sink::SinkExt;
use futures::stream::SplitSink;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// 每条连接的发送队列深度
const CONNECTION_OUTBOX: usize = 256;

/// 一条连接的发送端：所有推送方只持有它
pub(crate) type WsSink = mpsc::Sender<Message>;

// ─── 发送队列 ───────────────────────────────────────────────────

/// 开出发送队列，并起一个独占 socket 写半边的 writer 任务。
/// 写端全关或写失败 → 任务结束 → 取消关闭令牌（转发任务与读循环随之收场）。
pub(crate) fn start_writer(
    mut socket: SplitSink<WebSocket, Message>,
    closed: CancellationToken,
) -> WsSink {
    let (sink, mut outbox) = mpsc::channel(CONNECTION_OUTBOX);
    tokio::spawn(async move {
        while let Some(message) = outbox.recv().await {
            if socket.send(message).await.is_err() {
                break;
            }
        }
        closed.cancel();
    });
    sink
}

// ─── 推一帧 ─────────────────────────────────────────────────────

/// 一次推送的结果：送达 / 连接已断（终止转发任务）
pub(crate) enum SendOutcome {
    Sent,
    Closed,
}

/// 推一条通知。一次序列化：参数直接内联进通知（先 to_value 建 Value 树、再
/// to_string 遍历它，是每条通知每连接两遍分配）
pub(crate) async fn notify<T: serde::Serialize>(
    sink: &WsSink,
    method: &str,
    params: &T,
) -> SendOutcome {
    let text = serde_json::to_string(&wem_protocol::wire::jsonrpc::NotificationRef::new(
        method, params,
    ))
    .unwrap_or_default();
    // 队列满时等待而不是丢帧：压力留给本连接自己的转发任务，广播随即落到
    // RecvError::Lagged——那条路径已带显式的「重取状态」通知
    match sink.send(Message::Text(text.into())).await {
        Ok(()) => SendOutcome::Sent,
        // 写端关闭 = 连接没了：转发任务可以退出
        Err(_) => SendOutcome::Closed,
    }
}
