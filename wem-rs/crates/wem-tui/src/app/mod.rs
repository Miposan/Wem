//! App — TUI 应用状态机（子模块入口）
//!
//! App struct 按职责拆分为子 struct + 分文件 impl 块：
//! - 子 struct（数据）：input / chat / scroll / agent_comm / overlay / env
//! - impl 块（逻辑）：key_handling / agent_events / session_ops / mouse_ops
//!
//! 本文件只含 App struct 定义、构造函数和共享类型（AppView/AppPhase）。
//! 命令表在 tui 根 commands.rs；会话恢复重建在 session_ops.rs；
//! git 状态采集在 env.rs。

pub mod docs_state;
pub mod input;
pub mod chat;
pub mod scroll;
pub mod agent_comm;
pub mod config_form;
pub mod overlay;
pub mod env;
pub mod key_handling;
pub mod agent_events;
pub mod session_ops;
pub mod sub_agents;
pub mod mouse_ops;

// Re-export 子 struct 和核心类型
pub use input::InputState;
pub use chat::{ChatState, ChatEntry, ToolCallStatus, format_args_json};
pub use scroll::ScrollState;
pub use agent_comm::{AgentComm, PendingPermissionCtx};
pub use overlay::{OverlayKind, OverlayScope, OverlayState};
pub use sub_agents::SubAgentState;
pub use env::EnvInfo;

use std::sync::Arc;

use crossterm::event::KeyEvent;

use crate::app::docs_state::DocsState;

// ─── 常量/枚举/辅助 ─────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppView { Chat, Docs }

#[derive(Debug, Clone, PartialEq)]
pub enum AppPhase {
    Idle,
    Thinking,
    Streaming,
    ExecutingTools,
    WaitingPermission,
    /// 等待用户回答提问（ask_user 浮层；键位 ↑↓/Enter/Esc）
    WaitingQuestion,
    Cancelling,
    /// 浮层打开（会话恢复 / 模型选择 / 帮助；kind 见 picker）
    Picking,
}

// ─── App ───────────────────────────────────────────────────

pub struct App {
    pub input: InputState,
    pub chat: ChatState,
    pub scroll: ScrollState,
    pub agent: AgentComm,
    pub picker: OverlayState,
    /// 子 agent 观察状态（/agents 全景 + 实时缓冲 + 二级视图）
    pub sub_agents: SubAgentState,
    pub config_form: config_form::ConfigFormState,
    /// 命令使用计数（tui-state.json 持久；驱动补全列表按频率排序）
    pub command_stats: std::collections::HashMap<String, u64>,
    pub env: EnvInfo,
    /// 自定义斜杠命令（.wem/commands/*.md；命令输入期间按 mtime 签名懒重读）
    pub custom_commands: Vec<crate::commands::CustomCommand>,
    pub custom_cmds_sig: Vec<(std::path::PathBuf, Option<std::time::SystemTime>)>,

    // 跨域
    pub view: AppView,
    pub docs: DocsState,
    pub phase: AppPhase,
    /// 当前计划（update_plan 全量提交；输入框上方一行进度）。
    /// None = 本会话尚无计划；全完成后保留显示直到新计划
    pub plan: Option<Vec<wem_protocol::event::PlanStep>>,
    /// /search 的词（tick 消费执行检索）
    pub pending_search: Option<String>,
    pub running: bool,
    pub tick_frame: u32,
    pub needs_redraw: bool,
    pub pending_docs_key: Option<KeyEvent>,
    pub pending_docs_refresh: bool,
    pub docs_cursor: Option<(u16, u16)>,
    /// /compact 后台任务结果通道（LLM 摘要耗时不定，不能阻塞主循环）
    pub compact_result_rx: Option<tokio::sync::mpsc::UnboundedReceiver<Result<(), String>>>,
}

impl App {
    pub async fn new(
        client: Arc<dyn crate::daemon_api::DaemonApi>,
        model: String,
        working_dir: std::path::PathBuf,
    ) -> Self {
        // 互不依赖的启动 RPC 并行（串行是 RTT×3，并行 ≈ 1 RTT）；
        // git 状态是本地读盘，混在一起零成本
        let (models, docs, summaries) = tokio::join!(
            client.list_models(),
            client.list_documents(),
            client.list_session_summaries(None),
        );
        let models = models.unwrap_or_default();
        let docs = docs.unwrap_or_default();
        let all = summaries.unwrap_or_default();
        let (git_branch, git_dirty) = wem_protocol::project::git_status(&working_dir);

        // 接续校验（项目锚定，对齐 Codex resume 语义）：
        // ① 同项目且上次会话仍在 → 接续；② 否则该项目最近会话；③ 都没有 → 新建（绑定目录）。
        // 换目录启动不再串到别的项目的会话。
        let ws_str = working_dir.to_string_lossy().into_owned();
        let state = session_ops::load_tui_state();
        let resume_id = if state.workspace.as_deref() == Some(ws_str.as_str()) {
            all.iter().find(|s| s.id == state.last_session_id).map(|s| s.id.clone())
        } else {
            None
        }
        .or_else(|| {
            all.iter()
                .find(|s| s.workspace.as_deref() == Some(ws_str.as_str()))
                .map(|s| s.id.clone())
        });

        let (session_id, resumed_entries) = match resume_id {
            Some(id) => {
                let messages = client.get_session(&id).await.unwrap_or_default();
                session_ops::save_tui_state(&id, &ws_str, &state.command_stats, &state.history, &state.theme); // 启动路径：state 尚未挂到 App，直接调函数
                (id, session_ops::rebuild_entries(&messages))
            }
            None => {
                let opts = wem_protocol::session::CreateSessionRequest {
                    model: Some(model.clone()),
                    working_dir: Some(ws_str.clone()),
                    ..Default::default()
                };
                let id = client.create_session(Some(opts)).await.unwrap_or_default();
                if id.is_empty() {
                    // 创建失败静默空 id 会把后续所有请求打到无效会话——显式提示
                    eprintln!("创建会话失败（daemon 是否在线？稍后重试）");
                }
                session_ops::save_tui_state(&id, &ws_str, &state.command_stats, &state.history, &state.theme);
                (id, Vec::new())
            }
        };

        let mut chat = ChatState::new();
        chat.set_entries(resumed_entries);
        if !chat.entries.is_empty() {
            chat.push_entry(ChatEntry::SystemInfo { text: "✓ 已接续上次会话（/new 开新会话）".into() });
        }

        // 输入历史从本地状态恢复（Ctrl+R 历史搜索跨启动可用）
        let mut input = InputState::new();
        input.history = state.history;

        Self {
            input,
            chat,
            scroll: ScrollState::new(),
            agent: AgentComm::new(client, models, session_id),
            picker: OverlayState::new(),
            sub_agents: SubAgentState::new(),
            config_form: config_form::ConfigFormState::new(),
            command_stats: state.command_stats,
            env: EnvInfo::new(model, working_dir, git_branch, git_dirty, state.theme),
            view: AppView::Chat,
            docs: DocsState::new(docs),
            phase: AppPhase::Idle,
            running: true,
            tick_frame: 0,
            needs_redraw: true,
            pending_docs_key: None,
            pending_docs_refresh: false,
            docs_cursor: None,
            compact_result_rx: None,
            custom_commands: Vec::new(),
            custom_cmds_sig: Vec::new(),
            plan: None,
            pending_search: None,
        }
    }
}

/// 从消息文本拆出 @图片路径 附件引用（TUI 的多模态入口）：@ 开头、路径存在
/// 且扩展名是图片的 token 取出为附件，其余文本原样保留（行结构不失）
pub fn split_image_refs(text: &str, working_dir: &std::path::Path) -> (String, Vec<String>) {
    let mut kept_lines: Vec<String> = Vec::new();
    let mut attachments: Vec<String> = Vec::new();
    for line in text.split('\n') {
        let mut kept: Vec<&str> = Vec::new();
        for token in line.split_whitespace() {
            let took = token.strip_prefix('@').is_some_and(|p| {
                let path = if std::path::Path::new(p).is_absolute() {
                    std::path::PathBuf::from(p)
                } else {
                    working_dir.join(p)
                };
                let s = path.to_string_lossy();
                if wem_protocol::message::ContentBlock::image_media_type(&s).is_some()
                    && path.is_file()
                {
                    attachments.push(s.into_owned());
                    true
                } else {
                    false
                }
            });
            if !took {
                kept.push(token);
            }
        }
        kept_lines.push(kept.join(" "));
    }
    (kept_lines.join("\n"), attachments)
}

#[cfg(test)]
mod split_refs_tests {
    use super::split_image_refs;

    /// @图片路径 拆为附件（存在且扩展名合法）；@非图片 与普通文本原样保留；
    /// 行结构不失
    #[test]
    fn splits_image_refs_only() {
        let dir = std::env::temp_dir().join(format!("wem_split_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("shot.png"), b"x").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();

        let (text, atts) = split_image_refs(
            "看这张 @shot.png 是报错\n第二行 @notes.txt 保留",
            &dir,
        );
        assert_eq!(atts.len(), 1, "@图片被拆出");
        assert!(atts[0].ends_with("shot.png"));
        assert!(text.contains("看这张 是报错"), "路径 token 移除: {text:?}");
        assert!(text.contains("@notes.txt"), "非图片 @ 引用保留");
        assert!(text.contains('\n'), "行结构保留");

        // 不存在的图片路径不拆（用户可能只是在写路径）
        let (text, atts) = split_image_refs("@missing.png", &dir);
        assert!(atts.is_empty());
        assert_eq!(text, "@missing.png");

        std::fs::remove_dir_all(&dir).ok();
    }
}
