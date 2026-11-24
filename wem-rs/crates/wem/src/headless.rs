//! headless 运行模式（`wem run -p`）：发一条指令、流式输出到 stdout、
//! 退出码反映成败——把这套 agent 塞进脚本与 CI 的入口。
//!
//! 语义约定：
//! - 每次运行新建会话（可预期、无历史污染）；会话 id 打到 stderr 供追踪
//! - 正文走 stdout（可管道消费），状态与错误走 stderr
//! - 审批：headless 无人审批——明确拒绝并置失败位（安全默认），
//!   被拒的工具会以「Permission denied」进模型上下文，模型自行绕行或收尾

use std::path::PathBuf;
use std::sync::Arc;

use wem_protocol::agent::event::{AgentEvent, QuestionReply, QuestionResolution};
use wem_protocol::agent::run::RunOutcome;
use wem_tui::daemon_api::DaemonApi;

/// 非交互执行主流程。返回进程退出码（0 成功 / 1 失败）
pub async fn run_headless(prompt: String, port: u16, working_dir: PathBuf) -> i32 {
    // 确保后台在跑（与终端客户端走同一条探活/拉起路径）
    if let Err(e) = super::process::ensure_daemon(port).await {
        eprintln!("{e}");
        return 1;
    }
    let ws_url = format!("ws://127.0.0.1:{port}/ws");
    let client: Arc<dyn DaemonApi> = match wem_tui::ws_client::AgentClient::connect(&ws_url).await {
        Ok(c) => Arc::new(c),
        Err(e) => {
            eprintln!("连 daemon 失败 ({ws_url}): {e}");
            return 1;
        }
    };

    let req = wem_protocol::agent::session::CreateSessionRequest {
        working_dir: Some(working_dir.to_string_lossy().into_owned()),
        ..Default::default()
    };
    let session_id = match client.create_session(Some(req)).await {
        Ok(id) => id,
        Err(e) => {
            eprintln!("建会话失败: {e}");
            return 1;
        }
    };
    eprintln!("session: {session_id}");

    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    // 先订阅再发：daemon 的 agent.event 通知按连接级订阅投递，发出消息
    // 再订会漏掉首发事件
    let mut rx = client.subscribe_events();
    if let Err(e) = client
        .start_chat(
            &session_id,
            wem_tui::daemon_api::StartChatRequest {
                message: prompt,
                request_id: format!("headless-{millis}"),
                // headless 是单发模式：一次一个 prompt，没有「忙时排队」的
                // 竞态，显式写死档位以免将来协议缺省漂移改掉这里的语义
                delivery: wem_protocol::agent::run::DeliveryMode::FollowUp,
                attachments: Vec::new(),
            },
        )
        .await
    {
        eprintln!("发送失败: {e}");
        return 1;
    }

    use std::io::Write as _;
    // headless 自己的拒绝（无人审批 / 无人回答）：模型也许能绕行成功，但这套
    // 脚本没有替代用户做决定，不该读成「跑通了」
    let mut refused = false;
    // 收口只看一个信号：一次 Run 恰好发一次 RunSettled（成功 / 取消 / 失败
    // 都一样），终态在 outcome 里。等事件流关闭才收工，失败那一轮会多等一截，
    // 还会把正常收尾报成「事件流中断」
    let outcome = loop {
        match rx.recv().await {
            Ok(AgentEvent::TextDelta { text }) => {
                print!("{text}");
                let _ = std::io::stdout().flush();
            }
            // Error 只是原因：收口信号随后就到，退出码由 outcome 决定
            Ok(AgentEvent::Error { message }) => {
                eprintln!("\n[error] {message}");
            }
            Ok(AgentEvent::PermissionRequired {
                approval_id,
                tool_name,
                message,
                ..
            }) => {
                eprintln!("\n[approval] {tool_name}: {message} — headless 模式自动拒绝");
                let _ = client
                    .resolve_permission(
                        &session_id,
                        &approval_id,
                        &wem_protocol::agent::permission::ApprovalDecision::Deny,
                    )
                    .await;
                refused = true;
            }
            // 提问同审批：显式回「未回答」——此前落进 Ok(_) 被忽略，
            // 脚本会静默等满服务端 10 分钟的回答窗口
            Ok(AgentEvent::UserQuestionRequired { questions, .. }) => {
                eprintln!(
                    "\n[question] 无人回答（{} 问）— 按未回答继续",
                    questions.len()
                );
                let _ = client
                    .resolve_question(
                        &session_id,
                        QuestionReply {
                            answers: Vec::new(),
                            resolution: QuestionResolution::Dismissed,
                        },
                    )
                    .await;
                refused = true;
            }
            Ok(AgentEvent::RunSettled { outcome }) => break outcome,
            Ok(_) => {}
            // 慢消费丢帧：正文可能缺几段，继续等落定（尽力而为的流式输出）
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
            Err(_) => {
                eprintln!("\n[error] 事件流中断");
                return 1;
            }
        }
    };
    println!();
    // 退出码：内核判定的终态 + headless 自己的拒绝（无人审批 / 无人回答）。
    // 脚本靠退出码判断跑通，静默降级不能算成功
    if refused || outcome != RunOutcome::Completed {
        1
    } else {
        0
    }
}
