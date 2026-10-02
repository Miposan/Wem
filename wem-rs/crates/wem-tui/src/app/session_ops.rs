//! 会话管理操作（impl App 扩展）
//!
//! /resume 列表加载、会话恢复/创建、统计展示、git 刷新。

use std::collections::HashMap;

use wem_protocol::message::{ContentBlock, Message, Role};

use crate::app::{App, AppPhase, ChatEntry, ToolCallStatus};

impl App {
    /// 落盘 TUI 本地状态（当前会话 + 命令统计 + 输入历史）。
    /// 调用方一律走这里——参数组装只写一处
    pub(crate) fn save_state(&self) {
        save_tui_state(
            &self.agent.session_id,
            &self.env.working_dir.to_string_lossy(),
            &self.command_stats,
            &self.input.history,
            &self.env.theme_name,
        );
    }

    pub(crate) async fn open_session_picker(&mut self) {
        self.reload_session_list().await;
        self.picker.kind = crate::app::OverlayKind::Session;
        self.picker.selected = 0;
        self.picker.filter.clear();
        if self.picker.resume_items.is_empty() {
            self.chat.push_entry(ChatEntry::SystemInfo { text: "没有可恢复的会话".into() });
        } else {
            self.phase = AppPhase::Picking;
        }
    }

    /// 按 scope 重新拉会话列表（本项目 = working_dir 过滤；全部 = 不过滤）
    pub(crate) async fn reload_session_list(&mut self) {
        let ws = match self.picker.scope {
            crate::app::OverlayScope::Project => {
                Some(self.env.working_dir.to_string_lossy().into_owned())
            }
            crate::app::OverlayScope::All => None,
        };
        self.picker.resume_items = self
            .agent
            .client
            .list_session_summaries(ws.as_deref())
            .await
            .unwrap_or_default();
        self.picker.selected = 0;
        self.picker.filter.clear();
    }

    /// /model 无参：模型选择浮层（选中项定位到当前模型）
    pub(crate) fn open_model_picker(&mut self) {
        if self.agent.models.is_empty() {
            self.chat.push_entry(ChatEntry::SystemInfo { text: "没有可用模型（检查 wem.json providers）".into() });
            return;
        }
        self.picker.kind = crate::app::OverlayKind::Model;
        self.picker.selected = self
            .agent
            .models
            .iter()
            .position(|m| *m == self.env.model)
            .unwrap_or(0);
        self.phase = AppPhase::Picking;
    }

    /// ? / /help：帮助浮层（按键速查 + 命令列表）
    pub(crate) fn open_help_overlay(&mut self) {
        self.picker.kind = crate::app::OverlayKind::Help;
        self.picker.selected = 0;
        self.phase = AppPhase::Picking;
    }

    /// Session 浮层的 d 删除（tick 消费）：destroy + 本地列表移除 + 索引钳位。
    /// 删的是当前会话时立即走新建管线（session_id 不留悬空值——发送路径
    /// 不做「死了再自动开新」的隐式恢复，显式管线的状态永远一致）
    pub(crate) async fn destroy_pending_session(&mut self) {
        let Some(id) = self.picker.pending_destroy.take() else { return };
        let _ = self.agent.client.destroy_session(&id).await;
        self.picker.resume_items.retain(|s| s.id != id);
        if self.agent.session_id == id {
            self.picker.pending_new_session = true;
            self.chat.push_entry(ChatEntry::SystemInfo { text: "当前会话已删除，正在开启新会话…".into() });
        }
        let n = self.picker.filtered_sessions().len();
        if n == 0 {
            self.phase = AppPhase::Idle;
        } else if self.picker.selected >= n {
            self.picker.selected = n - 1;
        }
    }

    /// 会话内历史检索（/search <词>；tick 消费）
    pub async fn apply_pending_search(&mut self) {
        let Some(q) = self.pending_search.take() else { return };
        match self.agent.client.search_history(&self.agent.session_id, &q).await {
            Ok(hits) if hits.is_empty() => self
                .chat
                .push_entry(ChatEntry::SystemInfo { text: format!("🔍 未找到：{q}") }),
            Ok(hits) => {
                let mut text = format!("🔍 「{q}」命中 {} 条：", hits.len());
                for (i, h) in hits.iter().take(10).enumerate() {
                    let one = h.replace('\n', " ");
                    let cut = one.floor_char_boundary(one.len().min(120));
                    text.push_str(&format!("\n  {}. {}", i + 1, &one[..cut]));
                }
                if hits.len() > 10 {
                    text.push_str("\n  …（只显示前 10 条）");
                }
                self.chat.push_entry(ChatEntry::SystemInfo { text });
                self.scroll.auto_follow = true;
            }
            Err(e) => self
                .chat
                .push_entry(ChatEntry::Error { text: format!("检索失败：{e}") }),
        }
    }

    /// 查看长任务输出（tick 消费；取尾部 4000 字进聊天区，防刷屏）
    pub async fn apply_pending_task_output(&mut self) {
        let Some(id) = self.sub_agents.pending_task_output.take() else { return };
        match self.agent.client.task_output(&self.agent.session_id, &id).await {
            Ok(text) => {
                let count = text.chars().count();
                let tail = if count > 4000 {
                    let cut = text.char_indices().nth(count - 4000).map(|(i, _)| i).unwrap_or(0);
                    format!("…（前部省略）\n{}", &text[cut..])
                } else {
                    text
                };
                self.chat.push_entry(ChatEntry::SystemInfo {
                    text: format!("── 任务 {id} 输出 ──\n{tail}"),
                });
                self.scroll.auto_follow = true;
            }
            Err(e) => self
                .chat
                .push_entry(ChatEntry::Error { text: format!("读取任务输出失败：{e}") }),
        }
    }

    /// 终止长任务（tick 消费；与模型侧 task_terminate 同一停止入口）
    pub async fn apply_pending_task_terminate(&mut self) {
        let Some(id) = self.sub_agents.pending_task_terminate.take() else { return };
        match self.agent.client.terminate_task(&self.agent.session_id, &id).await {
            Ok(true) => self
                .chat
                .push_entry(ChatEntry::SystemInfo { text: format!("⏹ 已终止任务 {id}") }),
            Ok(false) => self
                .chat
                .push_entry(ChatEntry::SystemInfo { text: format!("任务 {id} 已结束") }),
            Err(e) => self
                .chat
                .push_entry(ChatEntry::Error { text: format!("终止任务失败：{e}") }),
        }
    }

    /// 打开 /rewind 浮层（tick 拉快照点列表后开）
    pub async fn open_rewind_picker(&mut self) {
        match self.agent.client.list_snapshots(&self.agent.session_id).await {
            Ok(items) => {
                self.picker.snapshots = items
                    .into_iter()
                    .map(|(id, created_at, files)| super::overlay::RewindItem {
                        id,
                        created_at,
                        files,
                    })
                    .collect();
                if self.picker.snapshots.is_empty() {
                    self.chat.push_entry(ChatEntry::SystemInfo {
                        text: "本会话尚无编辑快照（agent 改过文件后才有）".into(),
                    });
                    return;
                }
                self.picker.selected = 0;
                self.picker.kind = super::OverlayKind::Rewind;
                self.phase = AppPhase::Picking;
            }
            Err(e) => self
                .chat
                .push_entry(ChatEntry::Error { text: format!("快照列表拉取失败：{e}") }),
        }
    }

    /// 执行 /rewind（tick 消费 pending_rewind）。成功提示由服务端
    /// SystemNotice 回来（撤销是状态变化，单一路径广播）
    pub async fn apply_pending_rewind(&mut self) {
        let Some(point) = self.picker.pending_rewind.take() else { return };
        if let Err(e) = self
            .agent
            .client
            .rewind_to_snapshot(&self.agent.session_id, &point)
            .await
        {
            self.chat.push_entry(ChatEntry::Error { text: format!("撤销失败：{e}") });
        }
    }

    pub async fn apply_pending_resume(&mut self) {
        let Some(id) = self.picker.pending_resume.take() else { return };
        let messages = match self.agent.client.get_session(&id).await {
            Ok(v) => v,
            Err(e) => {
                self.chat.push_entry(ChatEntry::Error { text: format!("会话不存在: {e}") });
                self.phase = AppPhase::Idle;
                return;
            }
        };
        let entries = rebuild_entries(&messages);
        self.agent.session_id = id.clone();
        // token 统计按会话归零：footer / /cost 显示的是「本会话花了多少」
        //（此前是 TUI 启动以来的累计，切会话不清零——误导读数）
        self.env.total_input_tokens = 0;
        self.env.total_output_tokens = 0;
        self.save_state();
        self.chat.set_entries(entries);
        self.chat.streaming_text.clear();
        self.chat.streaming_thinking.clear();
        self.agent.rx = None;
        self.input.clear();
        self.scroll.offset = 0;
        self.scroll.auto_follow = true;
        self.phase = AppPhase::Idle;
        self.chat.push_entry(ChatEntry::SystemInfo { text: "✓ 会话已就绪".into() });
    }

    pub async fn create_new_session(&mut self) {
        let opts = wem_protocol::session::CreateSessionRequest {
            model: Some(self.env.model.clone()),
            // 绑定当前目录：会话归属项目（列表过滤 / 多端可见性都依赖它）
            working_dir: Some(self.env.working_dir.to_string_lossy().into_owned()),
            ..Default::default()
        };
        match self.agent.client.create_session(Some(opts)).await {
            Ok(new_id) => self.picker.pending_resume = Some(new_id),
            Err(e) => self.chat.push_entry(ChatEntry::Error { text: format!("创建会话失败: {e}") }),
        }
    }

    pub async fn show_stats(&mut self) {
        match self.agent.client.stats().await {
            Ok(s) => {
                let mut lines = vec![
                    format!("步数 {} · 完成 {} · 出错 {} · 取消 {}", s.total_steps, s.completed, s.errors, s.cancelled),
                    format!("Tokens — in {} · out {}", s.total_tokens_in, s.total_tokens_out),
                ];
                if !s.tools.is_empty() {
                    lines.push("工具调用:".to_string());
                    for (name, calls, errors) in &s.tools {
                        let err = if *errors > 0 { format!("（{} 失败）", errors) } else { String::new() };
                        lines.push(format!("  {name} × {calls} {err}"));
                    }
                }
                self.chat.push_entry(ChatEntry::SystemInfo { text: lines.join("\n") });
            }
            Err(e) => self.chat.push_entry(ChatEntry::Error { text: format!("stats 失败: {e}") }),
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

// ─── TUI 本地状态（上次会话记忆）────────────────────────────

/// 状态文件路径：~/.wem/tui-state.json（跨启动记忆 last_session_id；
/// 与 daemon 数据同根，统一走 paths::data_root）
fn state_file_path() -> std::path::PathBuf {
    wem_protocol::paths::data_root().join("tui-state.json")
}

/// 全量落盘（id/workspace/命令使用计数/输入历史一起写，防互相覆盖）
pub(crate) fn save_tui_state(
    id: &str,
    workspace: &str,
    command_stats: &std::collections::HashMap<String, u64>,
    history: &[String],
    theme: &str,
) {
    let path = state_file_path();
    let _ = std::fs::create_dir_all(path.parent().unwrap_or(&path));
    let body = serde_json::json!({
        "last_session_id": id,
        "workspace": workspace,
        "command_stats": command_stats,
        "history": history,
        "theme": theme,
    });
    let _ = std::fs::write(&path, body.to_string());
}

/// TUI 本地状态（接续校验要同时匹配会话存在与项目一致；
/// command_stats 驱动命令补全按使用频率排序；
/// history 供 Ctrl+R 历史搜索跨启动使用）
pub(crate) struct TuiState {
    pub last_session_id: String,
    pub workspace: Option<String>,
    pub command_stats: std::collections::HashMap<String, u64>,
    pub history: Vec<String>,
    /// 界面主题名（空 = 默认）。TUI 自己的偏好，不进 wem.json
    pub theme: String,
}

pub(crate) fn load_tui_state() -> TuiState {
    let parsed = std::fs::read_to_string(state_file_path())
        .ok()
        .and_then(|c| serde_json::from_str::<serde_json::Value>(&c).ok());
    let get = |k: &str| {
        parsed
            .as_ref()
            .and_then(|v| v.get(k))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from)
    };
    let command_stats = parsed
        .as_ref()
        .and_then(|v| v.get("command_stats"))
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    let history = parsed
        .as_ref()
        .and_then(|v| v.get("history"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    TuiState {
        last_session_id: get("last_session_id").unwrap_or_default(),
        workspace: get("workspace"),
        command_stats,
        history,
        theme: get("theme").unwrap_or_default(),
    }
}

// ─── 会话恢复重建（从 mod.rs 迁入）─────────────────────────

/// 把会话历史消息重建为 UI 条目（/resume 恢复会话时的画面重建）
pub(crate) fn rebuild_entries(messages: &[Message]) -> Vec<ChatEntry> {
    let mut entries = Vec::new();
    let mut tool_index: HashMap<String, usize> = HashMap::new();
    for msg in messages {
        match msg.role {
            Role::System => {}
            Role::User => {
                for block in &msg.content {
                    match block {
                        ContentBlock::Text { text } => {
                            if text.starts_with("[Summary of earlier conversation:") {
                                entries.push(ChatEntry::SystemInfo { text: text.clone() });
                            } else {
                                entries.push(ChatEntry::UserMessage { text: text.clone() });
                            }
                        }
                        ContentBlock::ToolResult { tool_use_id, content, is_error } => {
                            if let Some(&idx) = tool_index.get(tool_use_id)
                                && let ChatEntry::ToolCard { status, result, .. } = &mut entries[idx] {
                                    *status = if *is_error { ToolCallStatus::Error } else { ToolCallStatus::Done };
                                    // 文字子块拼结果文本；图片子块附路径标注
                                    //（终端内嵌图片渲染是后续课题，先占位）
                                    let mut text = String::new();
                                    for sub in content {
                                        match sub {
                                            ContentBlock::Text { text: t } => text.push_str(t),
                                            ContentBlock::Image { path } => {
                                                text.push_str(&format!("\n[image] {path}"));
                                            }
                                            _ => {}
                                        }
                                    }
                                    *result = Some(text);
                                }
                        }
                        ContentBlock::Image { path } => {
                            // 用户贴图入口（第二刀）暂无，兜底占位防漏渲染
                            entries.push(ChatEntry::SystemInfo { text: format!("[image] {path}") });
                        }
                        ContentBlock::ToolUse { .. } => {}
                        ContentBlock::Thinking { .. } => {}
                    }
                }
            }
            Role::Assistant => {
                // 思考链挂到下一条正文上（历史顺序：Thinking 在 Text/ToolUse 之前）
                let mut pending_thinking: Option<String> = None;
                for block in &msg.content {
                    match block {
                        ContentBlock::Thinking { text } => {
                            pending_thinking = Some(text.clone());
                        }
                        ContentBlock::Text { text } => {
                            if !text.trim().is_empty() {
                                entries.push(ChatEntry::AssistantText { text: text.clone(), thinking: pending_thinking.take(), parsed: std::cell::OnceCell::new() });
                            }
                        }
                        ContentBlock::ToolUse { id, name, input } => {
                            tool_index.insert(id.clone(), entries.len());
                            // 历史重建的卡片无真实开始时刻；状态随后被配对的
                            // tool_result 回填为 Done/Error，占位值不会被显示
                            entries.push(ChatEntry::ToolCard { id: id.clone(), name: name.clone(), args_summary: summarize_args(input), status: ToolCallStatus::Running, result: None, summary: None, progress: None, started: std::time::Instant::now() });
                        }
                        // Image 只出现在 user 侧（工具结果 / 贴图），assistant 忽略
                        ContentBlock::Image { .. } => {}
                        ContentBlock::ToolResult { .. } => {}
                    }
                }
                // 纯思考轮（无正文无工具，流截断时出现）：思考独立成条，不丢显示
                if let Some(t) = pending_thinking {
                    entries.push(ChatEntry::AssistantText { text: String::new(), thinking: Some(t), parsed: std::cell::OnceCell::new() });
                }
            }
        }
    }
    // 收尾：仍为 Running 的 ToolCard = 历史里没有对应 tool_result（loop 中断/
    // 崩溃残留，如被 kill 的 shell 命令）。标记为中断，不显示假 spinner——
    // 否则恢复会话后看到「永不结束」的旋转图标和计时
    for entry in entries.iter_mut() {
        if let ChatEntry::ToolCard { status, result, .. } = entry
            && *status == ToolCallStatus::Running {
            *status = ToolCallStatus::Error;
            *result = Some("（未完成，进程中断）".to_string());
        }
    }
    entries
}

fn summarize_args(input: &serde_json::Value) -> String {
    // 模型偶发发 null args（协议异常）：摘要显示空，不让 "(null)" 上屏
    if input.is_null() {
        return String::new();
    }
    if let Some(obj) = input.as_object() {
        for key in &["command", "path", "file_path", "query", "pattern", "url"] {
            if let Some(v) = obj.get(*key).and_then(|v| v.as_str()) {
                return crate::ui::text::truncate_display(v, 60);
            }
        }
    }
    crate::ui::text::truncate_display(&input.to_string(), 60)
}


// ─── 命令后台执行（/permissions /compact /diff）────────────

impl App {
    /// /permissions：会话权限规则快照（deny 组在前；bypass 模型下 allow 无增量不存）
    pub async fn show_permissions(&mut self) {
        let id = self.agent.session_id.clone();
        match self.agent.client.list_permissions(&id).await {
            Ok(rules) => {
                let mut lines = vec!["Permission rules（deny 组在前，组内 Session > Project > Global）".to_string()];
                if rules.is_empty() {
                    lines.push("  （无 deny/ask 规则 — bypass 默认放行 + 危险路径硬拦截）".into());
                }
                for r in &rules {
                    let behavior = match r.behavior {
                        wem_protocol::permission::Behavior::Deny => "deny",
                        wem_protocol::permission::Behavior::Ask => "ask",
                        wem_protocol::permission::Behavior::Allow => "allow",
                    };
                    let source = match r.source {
                        wem_protocol::permission::RuleSource::Global => "global",
                        wem_protocol::permission::RuleSource::Project => "project",
                        wem_protocol::permission::RuleSource::Session => "session",
                    };
                    let content = r.value.rule_content.as_deref()
                        .map(|c| format!("({c})"))
                        .unwrap_or_default();
                    lines.push(format!("  {:<5} {:<8} {}{}", behavior, source, r.value.tool_name, content));
                }
                self.chat.push_entry(ChatEntry::SystemInfo { text: lines.join("\n") });
            }
            Err(e) => self.chat.push_entry(ChatEntry::Error { text: format!("permissions 失败: {e}") }),
        }
    }

    /// /compact：手动触发压缩（与自动压缩同一条管线）。
    /// LLM 摘要耗时不定（网络调用可达数十秒），同步 await 会冻结整个
    /// 主循环（画面卡住无响应）——改成后台 task 执行，结果经 channel
    /// 回传，tick 消费（consume_compact_result）。期间可再次输入命令。
    pub fn do_compact(&mut self) {
        if self.compact_result_rx.is_some() {
            self.chat.push_entry(ChatEntry::SystemInfo { text: "⏳ 压缩已在后台进行，请稍候".into() });
            return;
        }
        let id = self.agent.session_id.clone();
        let client = self.agent.client.clone();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        self.compact_result_rx = Some(rx);
        tokio::spawn(async move {
            let res = client.compact(&id).await;
            let _ = tx.send(res);
        });
        self.chat.push_entry(ChatEntry::SystemInfo {
            text: "⏳ 正在压缩上下文（LLM 摘要，可能耗时数十秒）…".into(),
        });
        self.needs_redraw = true;
    }

    /// tick 消费 /compact 后台结果（run.rs 每轮调用；结果到达即展示）
    pub fn consume_compact_result(&mut self) {
        let Some(rx) = &mut self.compact_result_rx else { return };
        let Ok(res) = rx.try_recv() else { return };
        self.compact_result_rx = None;
        match res {
            Ok(()) => self.chat.push_entry(ChatEntry::SystemInfo {
                text: "✓ 上下文已压缩：旧对话收进摘要，窗口已释放".into(),
            }),
            Err(e) => self.chat.push_entry(ChatEntry::Error { text: format!("compact 失败: {e}") }),
        }
        self.needs_redraw = true;
    }

    /// /diff：working_dir 的未提交改动（git diff --stat + 未跟踪文件）
    pub async fn show_diff(&mut self) {
        let dir = self.env.working_dir.clone();
        let out = tokio::task::spawn_blocking(move || {
            let stat = std::process::Command::new("git")
                .args(["diff", "--stat", "HEAD"])
                .current_dir(&dir)
                .output()
                .ok()?;
            let untracked = std::process::Command::new("git")
                .args(["status", "--porcelain"])
                .current_dir(&dir)
                .output()
                .ok()?;
            let stat_s = String::from_utf8_lossy(&stat.stdout).trim().to_string();
            let untracked_s = String::from_utf8_lossy(&untracked.stdout)
                .lines()
                .filter(|l| l.starts_with("??"))
                .map(|l| l.to_string())
                .collect::<Vec<_>>()
                .join("\n");
            let mut parts = Vec::new();
            if !stat_s.is_empty() {
                parts.push(stat_s);
            }
            if !untracked_s.is_empty() {
                parts.push(format!("untracked:\n{}", untracked_s));
            }
            (!parts.is_empty()).then(|| parts.join("\n"))
        })
        .await
        .unwrap_or(None);

        match out {
            Some(text) => self.chat.push_entry(ChatEntry::SystemInfo { text }),
            None => self.chat.push_entry(ChatEntry::SystemInfo {
                text: "无未提交改动（或非 git 仓库）".into(),
            }),
        }
    }
}
