//! 会话管理操作（impl App 扩展）
//!
//! /resume 列表加载、会话恢复/创建、统计展示、git 刷新。

use crate::tui::app::{App, AppPhase, ChatEntry, rebuild_entries};

impl App {
    pub(crate) async fn open_session_picker(&mut self) {
        self.picker.resume_items = self.agent.client.list_session_summaries().await.unwrap_or_default();
        self.picker.resume_selected = 0;
        if self.picker.resume_items.is_empty() {
            self.chat.entries.push(ChatEntry::SystemInfo { text: "没有可恢复的会话".into() });
        } else {
            self.phase = AppPhase::PickingSession;
        }
    }

    pub async fn apply_pending_resume(&mut self) {
        let Some(id) = self.picker.pending_resume.take() else { return };
        let (messages, mode) = match self.agent.client.get_session(&id).await {
            Ok(v) => v,
            Err(e) => {
                self.chat.entries.push(ChatEntry::Error { text: format!("会话不存在: {e}") });
                self.phase = AppPhase::Idle;
                return;
            }
        };
        let entries = rebuild_entries(&messages);
        self.agent.session_id = id;
        self.chat.entries = entries;
        self.agent.permission_mode = mode;
        self.chat.streaming_text.clear();
        self.chat.streaming_thinking.clear();
        self.agent.rx = None;
        self.input.clear();
        self.scroll.offset = 0;
        self.scroll.auto_follow = true;
        self.phase = AppPhase::Idle;
        self.chat.entries.push(ChatEntry::SystemInfo { text: "✓ 会话已恢复".into() });
    }

    pub async fn create_new_session(&mut self) {
        let opts = wem_protocol::session::CreateSessionRequest {
            model: Some(self.env.model.clone()),
            ..Default::default()
        };
        match self.agent.client.create_session(Some(opts)).await {
            Ok(new_id) => self.picker.pending_resume = Some(new_id),
            Err(e) => self.chat.entries.push(ChatEntry::Error { text: format!("创建会话失败: {e}") }),
        }
    }

    pub async fn show_stats(&mut self) {
        match self.agent.client.stats().await {
            Ok(s) => {
                let mut lines = vec![
                    format!("轮数 {} · 完成 {} · 出错 {} · 取消 {}", s.total_turns, s.completed, s.errors, s.cancelled),
                    format!("Tokens — in {} · out {}", s.total_tokens_in, s.total_tokens_out),
                ];
                if !s.tools.is_empty() {
                    lines.push("工具调用:".to_string());
                    for (name, calls, errors) in &s.tools {
                        let err = if *errors > 0 { format!("（{} 失败）", errors) } else { String::new() };
                        lines.push(format!("  {name} × {calls} {err}"));
                    }
                }
                self.chat.entries.push(ChatEntry::SystemInfo { text: lines.join("\n") });
            }
            Err(e) => self.chat.entries.push(ChatEntry::Error { text: format!("stats 失败: {e}") }),
        }
    }

    pub async fn refresh_git(&mut self) {
        let dir = self.env.working_dir.clone();
        let (branch, dirty) = tokio::task::spawn_blocking(move || {
            use std::process::Command;
            let out = match Command::new("git").args(["status", "-b", "--porcelain"]).current_dir(dir).output() {
                Ok(o) if o.status.success() => o,
                _ => return (None, 0u32),
            };
            let s = String::from_utf8_lossy(&out.stdout);
            let mut lines = s.lines();
            let branch = lines.next().and_then(|h| {
                h.strip_prefix("## ").map(|r| {
                    let name = r.split("...").next().unwrap_or(r);
                    name.split_whitespace().next().unwrap_or(name).to_string()
                })
            });
            let dirty = lines.filter(|l| !l.is_empty()).count() as u32;
            (branch, dirty)
        }).await.unwrap_or((None, 0));
        self.env.git_branch = branch;
        self.env.git_dirty = dirty;
    }
}
