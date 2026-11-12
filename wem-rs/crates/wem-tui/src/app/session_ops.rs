//! 会话管理操作（impl App 扩展）
//!
//! 会话列表加载、会话恢复/创建、统计展示、git 刷新。

use std::collections::HashMap;

use wem_protocol::message::{ContentBlock, Message};
use wem_protocol::session::MessageSource;

use crate::app::{App, AppPhase, ChatEntry, ToolCallStatus, UnitsState};

impl App {
    /// 会话还有未落定的工作时，不能清空、回退或离开。斜杠命令会绕过 Esc
    /// 的分层处理，这里守住同一条边界
    pub(crate) fn session_has_unsettled_work(&self) -> bool {
        self.phase.is_busy()
            || self.agent.pending_permission_ctx.is_some()
            || self.agent.pending_question.is_some()
            || !self.agent.queued_inputs.is_empty()
    }

    /// 拒绝会话历史变更，并给同一个操作提示。Esc 与斜杠命令共用这条守卫
    pub(crate) fn refuse_session_change(&mut self) -> bool {
        if !self.session_has_unsettled_work() {
            return false;
        }
        self.toast = Some(("先中断本轮并取回排队输入".into(), std::time::Instant::now()));
        self.needs_redraw = true;
        true
    }

    /// 空闲会话页返回启动页；列表由 tick 懒刷新，避免按键路径阻塞。
    pub(crate) fn return_to_landing(&mut self) {
        if self.refuse_session_change() {
            return;
        }
        self.agent.client.clear_focus();
        self.agent.session_id.clear();
        self.main.chat.clear();
        self.main.scroll.offset = 0;
        self.main.scroll.auto_follow = true;
        self.units = UnitsState::new();
        self.agent.queued_inputs.clear();
        self.agent.pending_dequeue_all = false;
        self.agent.pending_outgoing = None;
        self.agent.pending_permission_ctx = None;
        self.agent.pending_question = None;
        self.agent.cancel_started = None;
        self.phase = AppPhase::Idle;
        self.run_started = None;
        self.run_had_tools = false;
        self.last_run_elapsed = None;
        self.env.reset_usage();
        self.picker.close();
        self.picker.scope = crate::app::OverlayScope::Project;
        self.picker.selected = 0;
        self.picker.filter.clear();
        self.picker.confirm_delete = false;
        self.picker.pending_scope_reload = true;
        self.input.clear();
        self.landing = true;
        self.needs_redraw = true;
    }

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
            self.main.chat.push_entry(ChatEntry::SystemInfo {
                text: "没有可用模型（检查 wem.json providers）".into(),
            });
            return;
        }
        self.picker.kind = crate::app::OverlayKind::Model;
        self.picker.selected = self
            .agent
            .models
            .iter()
            .position(|m| *m == self.env.model)
            .unwrap_or(0);
        self.picker.open(crate::app::OverlayKind::Model);
    }

    /// ? / /help：帮助浮层（按键速查 + 命令列表）
    pub(crate) fn open_help_overlay(&mut self) {
        self.picker.selected = 0;
        self.picker.open(crate::app::OverlayKind::Help);
    }

    /// 会话选择页的 d 删除（tick 消费）：destroy + 本地列表移除 + 索引钳位。
    /// 删的是当前会话时立即走新建管线（session_id 不留悬空值——发送路径
    /// 不做「死了再自动开新」的隐式恢复，显式管线的状态永远一致）
    pub(crate) async fn destroy_pending_session(&mut self) {
        let Some(id) = self.picker.pending_destroy.take() else {
            return;
        };
        // 失败不假成功：此前 let _ 吞错后照样本地移除列表项、甚至为「已删除」
        // 的当前会话新建会话——RPC 失败时用户收到的是假回执
        if let Err(e) = self.agent.client.destroy_session(&id).await {
            self.main.chat.push_entry(ChatEntry::Error {
                text: format!("删除会话失败：{e}"),
            });
            return;
        }
        self.picker.resume_items.retain(|s| s.id != id);
        if self.agent.session_id == id {
            self.picker.pending_new_session = true;
            self.main.chat.push_entry(ChatEntry::SystemInfo {
                text: "当前会话已删除，正在开启新会话…".into(),
            });
        }
        let n = self.picker.filtered_sessions().len();
        if n == 0 {
            self.picker.close();
        } else if self.picker.selected >= n {
            self.picker.selected = n - 1;
        }
    }

    /// 会话内历史检索（/search <词>；tick 消费）
    pub async fn apply_pending_search(&mut self) {
        let Some(q) = self.pending_search.take() else {
            return;
        };
        match self
            .agent
            .client
            .search_history(&self.agent.session_id, &q)
            .await
        {
            Ok(hits) if hits.is_empty() => self.main.chat.push_entry(ChatEntry::SystemInfo {
                text: format!("🔍 未找到：{q}"),
            }),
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
                self.main.chat.push_entry(ChatEntry::SystemInfo { text });
                self.main.scroll.auto_follow = true;
            }
            Err(e) => self.main.chat.push_entry(ChatEntry::Error {
                text: format!("检索失败：{e}"),
            }),
        }
    }

    /// 打开 /rewind 浮层（tick 拉统一回退点后开）
    pub async fn open_rewind_picker(&mut self) {
        match self
            .agent
            .client
            .list_rewind_points(&self.agent.session_id)
            .await
        {
            Ok(items) => {
                self.picker.rewind_points = items;
                self.picker.rewind_points.reverse();
                if self.picker.rewind_points.is_empty() {
                    self.main.chat.push_entry(ChatEntry::SystemInfo {
                        text: "本会话尚无可回退的对话边界".into(),
                    });
                    return;
                }
                self.picker.selected = 0;
                self.picker.open(super::OverlayKind::Rewind);
            }
            Err(e) => self.main.chat.push_entry(ChatEntry::Error {
                text: format!("回退点列表拉取失败：{e}"),
            }),
        }
    }

    /// 执行 /rewind（tick 消费 pending_rewind）。成功提示由服务端
    /// SystemNotice 回来（撤销是状态变化，单一路径广播）
    pub async fn apply_pending_rewind(&mut self) {
        let Some(target) = self.picker.pending_rewind.take() else {
            return;
        };
        if let Err(e) = self
            .agent
            .client
            .rewind_conversation(&self.agent.session_id, &target.point_id, "tui rewind")
            .await
        {
            self.main.chat.push_entry(ChatEntry::Error {
                text: format!("撤销失败：{e}"),
            });
        }
    }

    /// /clear 的服务端一半：清空边界落流 + 清上下文。失败进主流程——这种
    /// 失败少见且要紧（界面已经空了，服务端还留着旧历史）
    pub async fn apply_pending_clear_session(&mut self) {
        self.pending_clear_session = false;
        match self
            .agent
            .client
            .clear_session(&self.agent.session_id)
            .await
        {
            Ok(()) => self.main.chat.push_entry(ChatEntry::SystemInfo {
                text: "已清空对话".into(),
            }),
            Err(e) => self.main.chat.push_entry(ChatEntry::Error {
                text: format!("清空服务端上下文失败：{e}（本地已清，切换会话可对齐）"),
            }),
        }
    }

    pub async fn apply_pending_resume(&mut self) {
        let Some(id) = self.picker.pending_resume.take() else {
            return;
        };
        let content = match self.agent.client.get_session(&id).await {
            Ok(v) => v,
            Err(e) => {
                self.main.chat.push_entry(ChatEntry::Error {
                    text: format!("会话不存在：{e}"),
                });
                self.picker.close();
                return;
            }
        };
        let entries = rebuild_entries(&content.messages);
        // 还原该会话的模型：会话级覆盖可能不同于全局默认，不还原的话
        // 顶部芯片显示的是全局默认（此前恢复会话后「模型又回去了」的来源）
        if !content.config.model.is_empty() {
            self.env.model = content.config.model.clone();
        }
        self.agent.session_id = id.clone();
        // 事件流按会话过滤：焦点跟着切（否则新会话的 roster 推送与系统
        // 通知在发首条消息前被丢）
        self.agent.client.set_focus(&id);
        // 执行单元状态随会话走：旧会话的子 agent / 任务观察全部作废，
        // 重置后 pending_roster 自动拉新会话的名册
        self.units = UnitsState::new();
        // 排队输入同理：那些 id 属于旧会话的服务端队列，跟着人走会在输入框
        // 标题挂一个永远清不掉的「⌛N 排队」（拿旧 id 对新会话 dequeue 必失败）
        self.agent.queued_inputs.clear();
        self.agent.pending_dequeue_all = false;
        // 轮次计时/标记清掉（上一会话的耗时不该标在新会话上）
        self.run_started = None;
        self.run_had_tools = false;
        self.last_run_elapsed = None;
        // 用量统计按会话归零：/cost 与上下文占比都描述当前会话
        self.env.reset_usage();
        self.save_state();
        self.main.chat.set_entries(entries);
        self.main.chat.streaming_text.clear();
        self.main.chat.streaming_thinking.clear();
        self.input.clear();
        self.main.scroll.offset = 0;
        self.main.scroll.auto_follow = true;
        // 会话切换只关浮层，不动运行状态——新会话从空闲开始（上面的重置
        // 已经把上一会话的轮次状态清掉了）
        self.picker.close();
        self.landing = false;
        self.phase = AppPhase::Idle;
        self.main.chat.push_entry(ChatEntry::SystemInfo {
            text: "✓ 会话已就绪".into(),
        });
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
            Err(e) => self.main.chat.push_entry(ChatEntry::Error {
                text: format!("创建会话失败：{e}"),
            }),
        }
    }

    pub async fn show_stats(&mut self) {
        match self.agent.client.stats().await {
            Ok(s) => {
                let mut lines = vec![
                    format!(
                        "步数 {} · 完成 {} · 出错 {} · 取消 {}",
                        s.total_steps, s.completed, s.errors, s.cancelled
                    ),
                    format!(
                        "Tokens — in {} · out {}",
                        s.total_tokens_in, s.total_tokens_out
                    ),
                ];
                if !s.tools.is_empty() {
                    lines.push("工具调用:".to_string());
                    for (name, calls, errors) in &s.tools {
                        let err = if *errors > 0 {
                            format!("（{} 失败）", errors)
                        } else {
                            String::new()
                        };
                        lines.push(format!("  {name} × {calls} {err}"));
                    }
                }
                self.main.chat.push_entry(ChatEntry::SystemInfo {
                    text: lines.join("\n"),
                });
            }
            Err(e) => self.main.chat.push_entry(ChatEntry::Error {
                text: format!("stats 失败: {e}"),
            }),
        }
    }

    /// 同步刷新工作区信息（项目名 + git；启动时用——那时还没有循环可挂）
    pub async fn refresh_git(&mut self) {
        let dir = self.env.working_dir.to_string_lossy().into_owned();
        if let Ok(info) = self.agent.client.workspace_info(&dir).await {
            self.apply_workspace_info(info);
        }
    }

    /// 后台刷新工作区信息：采集在内核做（一次 git 子进程 + 仓库 IO，大仓库
    /// 上百毫秒）。循环里 inline await 会让主循环停摆，改成挂后台跑，结果由
    /// poll_git_refresh 收
    pub fn spawn_git_refresh(&mut self) {
        let client = self.agent.client.clone();
        let dir = self.env.working_dir.to_string_lossy().into_owned();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let _ = tx.send(client.workspace_info(&dir).await);
        });
        self.git_rx = Some(rx);
    }

    /// 收后台结果（非阻塞：没回来就什么都不做）
    pub fn poll_git_refresh(&mut self) {
        let Some(rx) = self.git_rx.as_mut() else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok(info)) => {
                self.apply_workspace_info(info);
                self.git_rx = None;
                self.needs_redraw = true;
            }
            // 采集失败：保留上一次的值（显示旧状态好过显示空白）
            Ok(Err(_)) => self.git_rx = None,
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
            Err(tokio::sync::oneshot::error::TryRecvError::Closed) => self.git_rx = None,
        }
    }

    /// 应用工作区信息（项目名 + git 状态）
    fn apply_workspace_info(&mut self, info: wem_protocol::project::WorkspaceInfo) {
        if !info.name.is_empty() {
            self.env.project_name = info.name;
        }
        self.env.git_branch = info.git_branch;
        self.env.git_dirty = info.git_dirty;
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

/// 把会话历史消息重建为 UI 条目（恢复会话时的画面重建）
pub(crate) fn rebuild_entries(messages: &[Message]) -> Vec<ChatEntry> {
    let mut entries = Vec::new();
    let mut tool_index: HashMap<String, usize> = HashMap::new();
    for msg in messages {
        match msg.source {
            MessageSource::System => {}
            source if source != MessageSource::Assistant => {
                for block in &msg.content {
                    match block {
                        ContentBlock::Text { text } => {
                            if text.starts_with("[Summary of earlier conversation:") {
                                entries.push(ChatEntry::SystemInfo { text: text.clone() });
                            } else {
                                entries.push(ChatEntry::UserMessage { text: text.clone() });
                            }
                        }
                        ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            is_error,
                        } => {
                            if let Some(&idx) = tool_index.get(tool_use_id)
                                && let ChatEntry::ToolCard { status, result, .. } =
                                    &mut entries[idx]
                            {
                                *status = if *is_error {
                                    ToolCallStatus::Error
                                } else {
                                    ToolCallStatus::Done
                                };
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
                            entries.push(ChatEntry::SystemInfo {
                                text: format!("[image] {path}"),
                            });
                        }
                        ContentBlock::ToolUse { .. } => {}
                        ContentBlock::Thinking { .. } => {}
                    }
                }
            }
            // 走到这里的只剩 Assistant（上面的 guard 拦下了其余来源）
            _ => {
                // 思考链挂到下一条正文上（历史顺序：Thinking 在 Text/ToolUse 之前）
                let mut pending_thinking: Option<String> = None;
                for block in &msg.content {
                    match block {
                        ContentBlock::Thinking { text, .. } => {
                            pending_thinking = Some(text.clone());
                        }
                        ContentBlock::Text { text } => {
                            if !text.trim().is_empty() {
                                entries.push(ChatEntry::AssistantText {
                                    text: text.clone(),
                                    thinking: pending_thinking.take(),
                                    parsed: std::cell::OnceCell::new(),
                                });
                            }
                        }
                        ContentBlock::ToolUse { id, name, input } => {
                            tool_index.insert(id.clone(), entries.len());
                            // 历史重建的卡片无真实开始时刻；状态随后被配对的
                            // tool_result 回填为 Done/Error，占位值不会被显示
                            entries.push(ChatEntry::ToolCard {
                                id: id.clone(),
                                name: name.clone(),
                                args_summary: crate::app::summarize_args(name, input),
                                status: ToolCallStatus::Running,
                                result: None,
                                // 模型给的一句话说明（实时路径走工具自报 summary，
                                // 这里从参数补——同一张卡在恢复前后一个样）
                                summary: crate::app::args_description(input),
                                progress: None,
                                started: std::time::Instant::now(),
                            });
                        }
                        // Image 只出现在 user 侧（工具结果 / 贴图），assistant 忽略
                        ContentBlock::Image { .. } => {}
                        ContentBlock::ToolResult { .. } => {}
                    }
                }
                // 纯思考轮（无正文无工具，流截断时出现）：思考独立成条，不丢显示
                if let Some(t) = pending_thinking {
                    entries.push(ChatEntry::AssistantText {
                        text: String::new(),
                        thinking: Some(t),
                        parsed: std::cell::OnceCell::new(),
                    });
                }
            }
        }
    }
    // 收尾：仍为 Running 的 ToolCard = 历史里没有对应 tool_result（loop 中断/
    // 崩溃残留，如被 kill 的 shell 命令）。标记为中断，不显示假 spinner——
    // 否则恢复会话后看到「永不结束」的旋转图标和计时
    for entry in entries.iter_mut() {
        if let ChatEntry::ToolCard { status, result, .. } = entry
            && *status == ToolCallStatus::Running
        {
            *status = ToolCallStatus::Error;
            *result = Some("（未完成，进程中断）".to_string());
        }
    }
    entries
}

// ─── 命令后台执行（/permissions /compact /diff）────────────

impl App {
    /// /permissions：会话权限规则快照（deny 组在前；bypass 模型下 allow 无增量不存）
    pub async fn show_permissions(&mut self) {
        let id = self.agent.session_id.clone();
        match self.agent.client.list_permissions(&id).await {
            Ok(rules) => {
                let mut lines =
                    vec!["权限规则（deny 组在前，组内 Session > Project > Global）".to_string()];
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
                    let content = r
                        .value
                        .rule_content
                        .as_deref()
                        .map(|c| format!("({c})"))
                        .unwrap_or_default();
                    lines.push(format!(
                        "  {:<5} {:<8} {}{}",
                        behavior, source, r.value.tool_name, content
                    ));
                }
                self.main.chat.push_entry(ChatEntry::SystemInfo {
                    text: lines.join("\n"),
                });
            }
            Err(e) => self.main.chat.push_entry(ChatEntry::Error {
                text: format!("permissions 失败: {e}"),
            }),
        }
    }

    /// /compact：手动触发压缩（与自动压缩同一条管线）。
    /// LLM 摘要耗时不定（网络调用可达数十秒），同步 await 会冻结整个
    /// 主循环（画面卡住无响应）——改成后台 task 执行，结果经 channel
    /// 回传，tick 消费（consume_compact_result）。期间可再次输入命令。
    pub fn do_compact(&mut self) {
        if self.compact_result_rx.is_some() {
            self.main.chat.push_entry(ChatEntry::SystemInfo {
                text: "压缩已在后台进行，请稍候".into(),
            });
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
        self.main.chat.push_entry(ChatEntry::SystemInfo {
            text: "正在压缩上下文（LLM 摘要，可能耗时数十秒）…".into(),
        });
        self.needs_redraw = true;
    }

    /// tick 消费 /compact 后台结果（run.rs 每轮调用；结果到达即展示）
    pub fn consume_compact_result(&mut self) {
        let Some(rx) = &mut self.compact_result_rx else {
            return;
        };
        let Ok(res) = rx.try_recv() else { return };
        self.compact_result_rx = None;
        match res {
            Ok(()) => self.main.chat.push_entry(ChatEntry::SystemInfo {
                text: "✓ 上下文已压缩：旧对话收进摘要，窗口已释放".into(),
            }),
            Err(e) => self.main.chat.push_entry(ChatEntry::Error {
                text: format!("compact 失败: {e}"),
            }),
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
            Some(text) => self.main.chat.push_entry(ChatEntry::SystemInfo { text }),
            None => self.main.chat.push_entry(ChatEntry::SystemInfo {
                text: "无未提交改动（或非 git 仓库）".into(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::test_support::test_app;
    use wem_protocol::session::CreateSessionRequest;

    /// 恢复会话把 env.model 同步为「该会话的模型」：会话级覆盖可能不同于全局
    /// 默认——这正是「设了模型、重启后又回去」的来源
    #[tokio::test]
    async fn resume_syncs_model_from_session_config() {
        let mut app = test_app().await; // 默认模型 = "test"
        app.env.model = "stale".into();
        let id = app
            .agent
            .client
            .create_session(Some(CreateSessionRequest {
                model: Some("test".into()),
                working_dir: Some(app.env.working_dir.to_string_lossy().into_owned()),
                ..Default::default()
            }))
            .await
            .expect("建会话应成功");
        app.picker.pending_resume = Some(id);
        app.apply_pending_resume().await;
        assert_eq!(app.env.model, "test", "恢复会话应把模型同步为会话配置里的");
    }
}
