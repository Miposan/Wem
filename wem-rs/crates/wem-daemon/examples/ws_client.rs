//! WebSocket + JSON-RPC 验证 client（含 agent 流式）
//!
//! 连本地 daemon /ws，验证 block/document method + agent.chat 流式 notification。
//! 先起 daemon：cargo run -p wem-tui -- serve，再 cargo run -p wem-daemon --example ws_client。

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::time::timeout;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let url = "ws://127.0.0.1:6809/ws";
    println!("→ 连接 {url} ...");
    let (mut socket, resp) = connect_async(url).await?;
    println!("← 握手成功，HTTP {}\n", resp.status());

    // ── 同步 method ──
    rpc(
        &mut socket,
        "documents.list",
        r#"{"jsonrpc":"2.0","id":1,"method":"documents.list","params":{}}"#,
    )
    .await;
    rpc(
        &mut socket,
        "unknown.method",
        r#"{"jsonrpc":"2.0","id":2,"method":"unknown.method","params":{}}"#,
    )
    .await;

    // ── agent.chat 流式 ──
    println!("\n→ [agent.sessions.create] 建会话");
    socket
        .send(Message::Text(
            r#"{"jsonrpc":"2.0","id":10,"method":"sessions.create","params":{}}"#.into(),
        ))
        .await?;
    let sid = match socket.next().await {
        Some(Ok(Message::Text(t))) => {
            let v: Value = serde_json::from_str(&t)?;
            println!("← create 响应: {}", t.chars().take(120).collect::<String>());
            v["result"]["session_id"].as_str().map(|s| s.to_string())
        }
        _ => None,
    };

    if let Some(sid) = sid {
        println!("\n→ [agent.chat] session={sid} 发消息（等待流式 notification...）");
        let req = format!(
            r#"{{"jsonrpc":"2.0","id":11,"method":"session.send","params":{{"session_id":"{sid}","message":"用一句话介绍你自己"}}}}"#
        );
        socket.send(Message::Text(req.into())).await?;

        // 先收 agent.chat 的 reply（{ ok: true }），再收 notification 流
        let mut agent_text = String::new();
        let mut events = 0u32;
        while let Some(Ok(msg)) = timeout(Duration::from_secs(60), socket.next()).await? {
            let Message::Text(t) = msg else { continue };
            let v: Value = match serde_json::from_str(&t) {
                Ok(v) => v,
                Err(_) => continue,
            };
            if v.get("method").and_then(|m| m.as_str()) == Some("agent.event") {
                events += 1;
                let ev = &v["params"];
                let etype = ev.get("type").and_then(|t| t.as_str()).unwrap_or("");
                if etype == "text_delta"
                    && let Some(text) = ev.get("text").and_then(|t| t.as_str())
                {
                    agent_text.push_str(text);
                }
                if etype == "done" || etype == "error" {
                    println!(
                        "← 收到终止事件 ({}): {}",
                        etype,
                        t.chars().take(100).collect::<String>()
                    );
                    break;
                }
            }
        }
        println!("\n✓ agent 流式完成：共 {events} 个事件");
        println!("✓ agent 回复: {agent_text}");
    } else {
        println!("（未拿到 session_id，跳过 agent.chat）");
    }

    println!("\n✓ 全部 round-trip 完成");
    Ok(())
}

async fn rpc(socket: &mut WsStream, label: &str, req: &str) {
    println!("→ [{label}] 发送: {req}");
    socket.send(Message::Text(req.into())).await.unwrap();
    if let Some(Ok(Message::Text(t))) = socket.next().await {
        let snippet: String = t.chars().take(140).collect();
        println!(
            "← [{label}] 响应: {snippet}{}\n",
            if t.len() > 140 { "..." } else { "" }
        );
    }
}
