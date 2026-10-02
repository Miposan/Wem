//! SubAgentState — 子 agent 观察状态（全景 / 实时缓冲 / 二级视图）
//!
//! 主对话只插「派发 / 结束」提示条，子 agent 的过程文字不走主对话，统一
//! 收在这里：全景（session.roster）、实时文本缓冲（子 agent 事件流投影）、
//! 二级视图（存档投影 + 实时缓冲合并）。

use std::collections::{HashMap, HashSet};

use wem_protocol::event::AgentEvent;
use wem_protocol::message::{ContentBlock, Message};
use wem_protocol::session::{RosterEntry, SessionRoster};

/// 子 agent 观察状态：/agents 全景 + 各子 agent 实时文本缓冲 + 二级视图
pub struct SubAgentState {
    /// 全景数据（session.roster 拉取；None = 未拉取）
    pub roster: Option<SessionRoster>,
    /// 子 agent 列表的选中索引（主 agent 与 bash 只展示不可选）
    pub selected: usize,
    /// 二级视图正在观察的子 agent id（None = 未观察）
    pub viewing: Option<String>,
    /// 观察中的存档投影（进入时拉取；与实时缓冲合并显示）
    pub viewing_archive: String,
    /// 各子 agent 实时文本缓冲（运行中增长；agent_id → 原始文本）
    pub buffers: HashMap<String, String>,
    /// 已插「已派发」提示条的 agent（防重；落定时移除，允许再次派发）
    pub notified: HashSet<String>,
    /// tick 消费：拉全景
    pub pending_roster: bool,
    /// tick 消费：进入某子 agent 二级视图（全景浮层 Enter 键）
    pub pending_view: Option<String>,
    /// tick 消费：取消某子 agent（全景浮层 d 键）
    pub pending_cancel: Option<String>,
    /// tick 消费：查看某长任务输出（全景浮层选中任务段时 Enter）
    pub pending_task_output: Option<String>,
    /// tick 消费：终止某长任务（全景浮层选中任务段时 d）
    pub pending_task_terminate: Option<String>,
}

impl SubAgentState {
    pub fn new() -> Self {
        Self {
            roster: None,
            selected: 0,
            viewing: None,
            viewing_archive: String::new(),
            buffers: HashMap::new(),
            notified: HashSet::new(),
            pending_roster: false,
            pending_view: None,
            pending_cancel: None,
            pending_task_output: None,
            pending_task_terminate: None,
        }
    }

    /// 子 agent 列表（可选中 / 操作的条目）
    pub fn sub_agents(&self) -> Vec<&RosterEntry> {
        self.roster
            .as_ref()
            .map(|r| r.sub_agents.iter().collect())
            .unwrap_or_default()
    }

    /// 全景可选列表长度：子 agent 段 + 长任务段（主 agent 只展示不可选）
    pub fn selectable_len(&self) -> usize {
        let subs = self.sub_agents().len();
        let tasks = self.roster.as_ref().map(|r| r.tasks.len()).unwrap_or(0);
        subs + tasks
    }

    /// 选中项是子 agent 时的 id（selected 落在子 agent 段）
    pub fn selected_sub_agent(&self) -> Option<String> {
        self.sub_agents().get(self.selected).map(|e| e.id.clone())
    }

    /// 选中项是长任务时的 id（selected 落在任务段）
    pub fn selected_task(&self) -> Option<String> {
        let subs_len = self.sub_agents().len();
        if self.selected < subs_len {
            return None;
        }
        let roster = self.roster.as_ref()?;
        roster.tasks.get(self.selected - subs_len).map(|e| e.id.clone())
    }

    /// 是否有运行中的子 agent（notified 恰好等于活跃集：派发时插入、
    /// 落定时移除）。tick 用——有子 agent 在跑要保持快 tick 及时拉事件
    pub fn has_running_sub(&self) -> bool {
        !self.notified.is_empty()
    }

    /// 二级视图完整文本（存档投影 + 实时缓冲，渲染侧按行切分）
    pub fn viewing_text(&self) -> String {
        let mut text = self.viewing_archive.clone();
        if let Some(id) = &self.viewing
            && let Some(buf) = self.buffers.get(id)
                && !buf.is_empty() {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(buf);
                }
        text
    }
}

impl Default for SubAgentState {
    fn default() -> Self {
        Self::new()
    }
}

/// 实时 AgentEvent → 追加进子 agent 文本缓冲。
/// 返回该事件是否为「落定」（RunSettled / Error，供提示条判断）
pub fn agent_event_append(buf: &mut String, event: &AgentEvent) -> bool {
    match event {
        AgentEvent::TextDelta { text } => buf.push_str(text),
        AgentEvent::ThinkingDelta { text } => {
            buf.push('\n');
            buf.push_str(text);
            buf.push('\n');
        }
        AgentEvent::ToolCallBegin { name, args, .. } => {
            buf.push('\n');
            buf.push_str(&format!("⚙ {name} {}", crate::app::format_args_json(args)));
            buf.push('\n');
        }
        AgentEvent::ToolCallEnd { result_summary, .. } => {
            buf.push_str(result_summary);
            buf.push('\n');
        }
        AgentEvent::RunSettled => {
            buf.push_str("\n（完成）\n");
            return true;
        }
        AgentEvent::Error { message } => {
            buf.push_str(&format!("\n（错误）{message}\n"));
            return true;
        }
        // Usage / StepProgress / PhaseChanged / PermissionRequired / LoopEnd /
        // SystemNotice：过程细节，无观察展示价值，不进缓冲
        _ => {}
    }
    false
}

/// 存档 Message → 文本（二级视图的存档投影）。
/// 与主对话 rebuild_entries 同思路，但输出纯文本行而非结构化卡片
pub fn message_to_text(message: &Message) -> String {
    let mut out = String::new();
    for block in &message.content {
        match block {
            ContentBlock::Text { text } => {
                out.push_str(text);
                out.push('\n');
            }
            ContentBlock::Thinking { text } => {
                out.push_str("[思考]\n");
                out.push_str(text);
                out.push('\n');
            }
            ContentBlock::ToolUse { name, input, .. } => {
                out.push_str(&format!("⚙ {name} {}\n", crate::app::format_args_json(input)));
            }
            ContentBlock::ToolResult { content, .. } => {
                // 结果子块拼文本（对齐 rebuild_entries 的投影）
                for sub in content {
                    if let ContentBlock::Text { text } = sub {
                        out.push_str(text);
                        out.push('\n');
                    }
                }
            }
            ContentBlock::Image { path } => {
                out.push_str(&format!("[image] {path}\n"));
            }
        }
    }
    out
}

// ─── App 扩展：/agents 全景与二级视图的异步操作（tick 消费）────────

use crate::app::{App, AppPhase, ChatEntry, OverlayKind};

impl App {
    /// 打开 /agents 全景：拉 session.roster，进入全景浮层。
    /// 顺手清理失效缓冲：已释放（不在册）的子 agent 的实时文本缓冲
    /// 无人再引用，不清会随会话时长无限累积
    pub async fn open_agents(&mut self) {
        match self.agent.client.session_roster(&self.agent.session_id).await {
            Ok(roster) => {
                self.sub_agents.buffers.retain(|id, _| {
                    roster.sub_agents.iter().any(|e| &e.id == id)
                });
                self.sub_agents.roster = Some(roster);
                self.sub_agents.selected = 0;
                self.picker.kind = OverlayKind::Agents;
                self.phase = AppPhase::Picking;
            }
            Err(e) => {
                self.chat.push_entry(ChatEntry::Error { text: format!("获取子 agent 列表失败: {e}") });
            }
        }
    }

    /// 进入子 agent 二级视图：拉存档、缓存投影，实时缓冲在渲染侧合并
    pub async fn enter_agent_detail(&mut self, agent_id: String) {
        let archive: String = self
            .agent
            .client
            .agent_log(&agent_id, 200)
            .await
            .unwrap_or_default()
            .iter()
            .map(message_to_text)
            .collect::<Vec<String>>()
            .join("\n");
        self.sub_agents.viewing_archive = archive;
        self.sub_agents.viewing = Some(agent_id);
        self.picker.kind = OverlayKind::AgentDetail;
        self.phase = AppPhase::Picking;
    }

    /// 取消选中的子 agent（全景浮层 d 键；tick 异步消费）
    pub async fn cancel_pending_agent(&mut self) {
        let Some(agent_id) = self.sub_agents.pending_cancel.take() else { return };
        let sid = self.agent.session_id.clone();
        if let Err(e) = self.agent.client.cancel_agent(&sid, &agent_id).await {
            self.chat.push_entry(ChatEntry::Error { text: format!("取消子 agent 失败: {e}") });
        }
        // 取消后状态变了，重拉全景刷新
        self.sub_agents.pending_roster = true;
    }
}
