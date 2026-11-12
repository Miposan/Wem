//! 实体行为面 — 三种实体的读输出与停止入口实现
//!
//! 创建者在出生时声明自己的行为：输出在哪、怎么读（TaskOutputSource），
//! 怎么停（TaskStop）。task_output / task_terminate 统一调它们，
//! 不按种类分派——工具域因此不认识任何实体的内部。

use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;

use super::registry::{TaskOutputSource, TaskStop};

/// 后台命令：读落盘文件（offset 为字符偏移，续读）
pub struct FileOutput {
    path: PathBuf,
}

impl FileOutput {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }
}

#[async_trait]
impl TaskOutputSource for FileOutput {
    async fn read(&self, offset: Option<usize>) -> String {
        // 字节读 + lossy：运行中的文件尾部可能正好切在多字节字符中间，
        // read_to_string 会整段报错。文件不存在 = 前台等待期（按约定不落盘）
        // 或任务尚无产出——如实说明，不说「不可读」
        let Ok(bytes) = tokio::fs::read(&self.path).await else {
            return "(暂无落盘输出：任务可能仍在前台等待期，或还没有产出)".to_string();
        };
        let content = match offset {
            None => String::from_utf8_lossy(&bytes).into_owned(),
            // offset 按字符数跳（与通知里「skip N chars」的语义一致）
            Some(skip) => String::from_utf8_lossy(&bytes).chars().skip(skip).collect(),
        };
        if content.is_empty() {
            "(尚无输出)".to_string()
        } else {
            content
        }
    }
}

/// 持久进程：内存缓冲快照（「现在打到哪了」——不等待，只收已产出的）
pub struct ProcessOutput {
    manager: Arc<crate::agent::exec::ExecManager>,
    pid: u64,
}

impl ProcessOutput {
    pub fn new(manager: Arc<crate::agent::exec::ExecManager>, pid: u64) -> Self {
        Self { manager, pid }
    }
}

#[async_trait]
impl TaskOutputSource for ProcessOutput {
    async fn read(&self, _offset: Option<usize>) -> String {
        let Some(proc) = self.manager.get(self.pid) else {
            return "(进程已结束或被清理)".to_string();
        };
        let out = proc.yield_output(std::time::Duration::from_millis(0)).await;
        let state = if out.running {
            "running".to_string()
        } else {
            format!("exited ({:?})", out.exit_code)
        };
        if out.output.is_empty() {
            format!("(process {}, {}, no new output)", out.process_id, state)
        } else {
            format!("(process {}, {}) {}", out.process_id, state, out.output)
        }
    }
}

/// 子 agent：存档尾部（事件日志的尾 n 条投影成文本——
/// 复用 Session::agent_log_tail 的投影逻辑，但作为输出源不依赖 Session）
pub struct AgentLogSource {
    /// 日志键（= agent id）已在 AgentEventLog 里，无需重复持有
    event_log: crate::agent::sessions::agent_event_log::AgentEventLog,
}

impl AgentLogSource {
    pub fn new(event_log: crate::agent::sessions::agent_event_log::AgentEventLog) -> Self {
        Self { event_log }
    }
}

const TAIL_EVENTS: usize = 10;

#[async_trait]
impl TaskOutputSource for AgentLogSource {
    async fn read(&self, _offset: Option<usize>) -> String {
        // offset 续读对存档尾部无意义（尾部随时间移动），忽略并返回当前尾部
        let events = self.event_log.tail(TAIL_EVENTS).unwrap_or_default();
        let mut lines = Vec::with_capacity(events.len());
        for event in events {
            use crate::agent::sessions::events::HistoryEvent;
            match event {
                HistoryEvent::MessageAppended { message, .. } => match message.text_content() {
                    Some(text) => lines.push(format!(
                        "[{}] {}",
                        message.source,
                        crate::util::truncate_chars(text.trim(), 200)
                    )),
                    None => continue,
                },
                HistoryEvent::ConversationCompacted { .. } => {
                    lines.push("── 上下文压缩 ──".to_string())
                }
                HistoryEvent::ConversationCleared => lines.push("── 对话已清空 ──".to_string()),
                HistoryEvent::ConversationRewound { reason, .. } => {
                    lines.push(format!("── 对话已回退：{reason} ──"));
                }
                HistoryEvent::InputEnqueued { message, .. } => match message.text_content() {
                    Some(text) => lines.push(format!(
                        "[排队] {}",
                        crate::util::truncate_chars(text.trim(), 200)
                    )),
                    None => continue,
                },
                HistoryEvent::InputClaimed { .. } => continue,
            }
        }
        if lines.is_empty() {
            "(暂无存档)".to_string()
        } else {
            lines.join(
                "
",
            )
        }
    }
}

/// 后台命令：停止 = 取消任务令牌（监视循环 select 到它，落 Cancelled 并写输出文件）
pub struct TokenStop {
    token: tokio_util::sync::CancellationToken,
}

impl TokenStop {
    pub fn new(token: tokio_util::sync::CancellationToken) -> Self {
        Self { token }
    }
}

#[async_trait]
impl TaskStop for TokenStop {
    async fn stop(&self) -> bool {
        if self.token.is_cancelled() {
            return false;
        }
        self.token.cancel();
        true
    }
}

/// 持久进程：停止 = 终止并摘除（ExecManager::remove 内部落定 Cancelled）
pub struct ProcessStop {
    manager: Arc<crate::agent::exec::ExecManager>,
    session_id: String,
    pid: u64,
}

impl ProcessStop {
    pub fn new(
        manager: Arc<crate::agent::exec::ExecManager>,
        session_id: String,
        pid: u64,
    ) -> Self {
        Self {
            manager,
            session_id,
            pid,
        }
    }
}

#[async_trait]
impl TaskStop for ProcessStop {
    async fn stop(&self) -> bool {
        self.manager.remove(&self.session_id, self.pid)
    }
}

/// 子 agent：停止 = 打断当前轮、保留实体（回待机，可再派）。
/// 想撤出池子用 release_agent，那是另一件事
pub struct SubAgentStop {
    session: std::sync::Weak<crate::agent::sessions::session::Session>,
    agent_id: String,
}

impl SubAgentStop {
    pub fn new(session: &Arc<crate::agent::sessions::session::Session>, agent_id: String) -> Self {
        Self {
            session: Arc::downgrade(session),
            agent_id,
        }
    }
}

#[async_trait]
impl TaskStop for SubAgentStop {
    async fn stop(&self) -> bool {
        let Some(session) = self.session.upgrade() else {
            return false;
        };
        session.cancel_sub_agent(&self.agent_id).await.is_ok()
    }
}

// ─── 单元测试 ──────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// 文件不存在（前台等待期 / 尚无产出）：如实说明，不说「不可读」
    #[tokio::test]
    async fn missing_file_reports_no_output_yet() {
        let path = std::env::temp_dir().join(format!("nope-{}.txt", uuid::Uuid::new_v4()));
        let src = FileOutput::new(path);
        let text = src.read(None).await;
        assert!(text.contains("暂无"), "应说明暂无输出而非不可读: {text}");
    }

    /// offset 按字符续读：中文按字符数跳，不按字节切
    #[tokio::test]
    async fn offset_skips_chars_not_bytes() {
        let path = std::env::temp_dir().join(format!("sink-{}.txt", uuid::Uuid::new_v4()));
        std::fs::write(&path, "你好世界").unwrap();
        let src = FileOutput::new(path.clone());
        assert_eq!(src.read(Some(2)).await, "世界");
        let _ = std::fs::remove_file(&path);
    }
}
