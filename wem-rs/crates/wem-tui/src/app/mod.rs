//! App — TUI 应用状态机（子模块入口）
//!
//! App struct 按职责拆分为子 struct + 分文件 impl 块：
//! - 子 struct（数据）：input / chat / scroll / agent_comm / overlay / env
//! - impl 块（逻辑）：key_handling / agent_events / session_ops / mouse_ops
//!
//! 本文件只含 App struct 定义、构造函数和共享类型（AppView/AppPhase）。
//! 命令表在 tui 根 commands.rs；会话恢复重建在 session_ops.rs；
//! git 状态采集在 env.rs。

pub mod active_view;
pub mod agent_comm;
pub mod agent_events;
pub mod async_ops;
pub mod chat;
pub mod config_form;
pub mod context_view;
pub mod env;
pub mod input;
pub mod key_handling;
pub mod landing;
pub mod mouse_ops;
pub mod overlay;
pub mod projection;
pub mod scroll;
pub mod session_ops;
mod stall;
pub mod stream_pacer;
pub mod tool_display;
pub mod units;
pub mod visual_cache;

// Re-export 子 struct 和核心类型
pub use agent_comm::{AgentComm, PendingPermissionCtx};
pub use chat::{
    ChatEntry, ChatState, ChatView, ThinkingKey, ToolCallStatus, args_description, summarize_args,
};
pub use context_view::{ContextSection, ContextViewState};
pub use env::EnvInfo;
pub use input::InputState;
pub use landing::{LandingScope, LandingState};
pub use overlay::{OverlayKind, OverlayState};
pub use projection::project_message;
pub use scroll::ScrollState;
pub use stream_pacer::StreamPacer;
pub use units::{ObserveTarget, UnitsState};

use std::sync::Arc;

// ─── 常量/枚举/辅助 ─────────────────────────────────────────

/// 回复进行到哪了。**只描述运行状态**——浮层的开合是另一件事，见
/// OverlayState::open（此前把「浮层打开」也塞进这个枚举，两个正交维度
/// 共用一个变量，关浮层就会把运行状态写成 Idle）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppPhase {
    Idle,
    Thinking,
    Streaming,
    ExecutingTools,
    WaitingPermission,
    /// 等待用户回答提问（ask_user 浮层；键位 ↑↓/Enter/Esc）
    WaitingQuestion,
    Cancelling,
}

impl AppPhase {
    /// 画面是否在动（spinner / 状态词点点）。按需帧调度的依据：只有这些
    /// 阶段需要 80ms 节拍持续重绘，其余阶段（含审批、提问两个静态等待）
    /// 与空闲一样降慢 tick
    pub fn is_busy(self) -> bool {
        matches!(
            self,
            AppPhase::Thinking
                | AppPhase::Streaming
                | AppPhase::ExecutingTools
                | AppPhase::Cancelling
        )
    }
}

// ─── App ───────────────────────────────────────────────────

pub struct App {
    pub input: InputState,
    /// 主对话视图（对话内容 + 滚动；与子 agent 观察视图同构）
    pub main: ChatView,
    /// 已装载会话的完整消息与当前可见窗口（只投影尾部，向上滚动再扩页）
    pub(crate) history_window: session_ops::HistoryWindow,
    pub agent: AgentComm,
    pub picker: OverlayState,
    /// `/context` 的独立全屏页面；不占通用浮层状态。
    pub context_view: ContextViewState,
    pub landing_state: LandingState,
    /// 独立启动页。true 时不渲染聊天托盘，也不把会话列表当浮层处理。
    pub landing: bool,
    /// 执行单元条与观察视图状态（roster + 实时缓冲 + 观察目标）
    pub units: UnitsState,
    pub config_form: config_form::ConfigFormState,
    /// 命令使用计数（tui-state.json 持久；驱动补全列表按频率排序）
    pub command_stats: std::collections::HashMap<String, u64>,
    pub env: EnvInfo,
    /// 自定义斜杠命令（.wem/commands/*.md；命令输入期间按 mtime 签名懒重读）
    pub custom_commands: Vec<crate::commands::CustomCommand>,
    pub custom_cmds_sig: Vec<(std::path::PathBuf, Option<std::time::SystemTime>)>,
    /// 上次自定义命令目录检查（1 秒节流：read_dir + 每文件 stat 不应按键触发）
    pub custom_cmds_checked_at: Option<std::time::Instant>,

    // 跨域
    pub(crate) async_state: async_ops::AsyncState,
    pub phase: AppPhase,
    pub running: bool,
    pub tick_frame: u32,
    /// 本轮 loop 起点与「做过工具」标记（轮次耗时本地计，不动协议）
    pub run_started: Option<std::time::Instant>,
    /// 最近一次「有进展」的时刻（任何流式增量 / 工具事件 / 阶段变化 / 名册
    /// 推送，以及用户把控制权交回 agent 的动作）。只在事件入口与提交处打点，
    /// tick 不打点——它是「静默了多久」的起点（判据见 stall.rs）
    pub(crate) last_activity: std::time::Instant,
    /// 轻反馈短暂提示（复制回执等）：输入框标题显示约 2.5 秒后自灭——
    /// 一次性回执不刷主对话流
    pub toast: Option<(String, std::time::Instant)>,
    /// 退出武装时刻：空闲时第一次 Ctrl+C 只进入武装态（提示再按一次），窗口内
    /// 第二击才真退出——参考产品都做两段式，一次误触不该丢掉整个界面。
    /// 纯 UI 状态，与运行状态机无关
    pub quit_armed_at: Option<std::time::Instant>,
    pub needs_redraw: bool,
    /// 本帧光标落点（谁在用输入就谁写：输入框；无 = 本帧
    /// 不给光标，终端光标隐藏）。渲染层只记录，落位由 run.rs 在同步更新块
    /// **之外**执行——块内的光标指令在部分终端不生效（Windows Terminal /
    /// xterm.js 的同步输出实现），表现就是「输入框有焦点却看不到光标」
    pub cursor_pos: Option<(u16, u16)>,
    /// 输入框是否持有键盘焦点。与 input_editable 正交——那个管「有没有模态占着
    /// 输入」，这个管「焦点在不在输入框」。**默认失焦**：启动即可用方向键 / 滚轮
    /// 滚对话流——终端常把滚轮转成方向键，聚焦时滚轮就变成翻输入历史，这个 bug
    /// 反复出现，焦点是它的正解。打字（任何编辑键）或点输入框（input_area 内）
    /// 聚焦；点对话流（body）失焦
    pub input_focused: bool,
    /// 输入框区域（渲染层每帧回写）：鼠标点击据此判断该聚焦输入还是让输入失焦
    pub input_area: ratatui::layout::Rect,
    /// 正在输入框里拖选：按下落在输入框内即置位，抬起时消费（拖出选区就复制）。
    /// 与对话区的拖选分开记：输入框的选区是「文本字节区间」，对话区是「屏幕格
    /// 区间」，两套坐标混用必然出错
    pub input_drag: bool,
    /// 左键按下的位置（点击判定用）。挂在 App 上而非某个滚动状态：按下与抬起
    /// 之间观察目标可能变化（名册刷新触发 set_observe），落在滚动状态上会让这次
    /// 点击被静默丢弃——条上点击「时好时坏」的根因就在这个耦合
    pub mouse_down: Option<(u16, u16)>,
}

/// 此刻占着输入的模态。按键路由、滚轮归属、「输入框能不能打字」都读它：
/// 各处各列一遍判断，漏一处就会出现「键被浮层吃了但光标还在闪」或反之
///（这个 bug 已经出现过一次，见 input_editable 的说明）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Modal {
    /// 浮层（会话 / 模型 / 帮助 / 配置 / 历史 / 快照）
    Picker,
    /// 下一次 Step 上下文的完整观察页
    Context,
    /// 权限审批卡
    Approval,
    /// 提问卡（ask_user）
    Question,
}

impl App {
    /// 此刻占着输入的模态；None = 输入框拿着键盘。
    ///
    /// 判据是**数据**而不是 phase：待审批/待作答这两个状态的真相就是
    /// pending_permission_ctx / pending_question 还在不在。phase 里的
    /// WaitingPermission/WaitingQuestion 只表达「回复被挂起」（状态词用），
    /// 不再参与路由——两份判据曾漂移出「面板与输入框都空、按键被吞」的死态
    pub fn modal(&self) -> Option<Modal> {
        if self.picker.open {
            Some(Modal::Picker)
        } else if self.agent.pending_permission_ctx.is_some() {
            Some(Modal::Approval)
        } else if self.agent.pending_question.is_some() {
            Some(Modal::Question)
        } else if self.context_view.open {
            Some(Modal::Context)
        } else {
            None
        }
    }

    /// 输入框此刻是否可编辑。两个判据并列：
    ///
    /// 1. 没有模态占着输入；
    /// 2. 观察目标不是后台任务——任务不是可对话实体，观察任务时输入无处可
    ///    去（转发给主 agent 是静默歧义，看着像发给了任务）。所以任务视图
    ///    一律只读，回到主视图或子 agent 视图才能打字。
    ///
    /// **运行中可编辑**——回车把消息交给服务端排队，Alt+↑ 再取回。这是「能不
    /// 能打字」的唯一判定：渲染层的输入光标与边框、按键分发、鼠标归属全部
    /// 以此为准（此前渲染只在空闲画光标，而按键一直能进——运行中打字看不见
    /// 光标，用户以为光标丢了）
    pub fn input_editable(&self) -> bool {
        self.modal().is_none() && !matches!(self.units.observe, ObserveTarget::Task(_))
    }

    pub async fn new(
        client: Arc<dyn crate::daemon_api::DaemonApi>,
        model: String,
        working_dir: std::path::PathBuf,
        start_in_session_picker: bool,
    ) -> Self {
        // 互不依赖的启动 RPC 并行（串行是 RTT×N，并行 ≈ 1 RTT）；工作区信息
        // 也在其中——项目名与 git 状态由内核采集，客户端不跑 git
        let ws_str = working_dir.to_string_lossy().into_owned();
        let summary_workspace = start_in_session_picker.then_some(ws_str.as_str());
        let (models, summaries, ws_info) = tokio::join!(
            client.list_models(),
            client.list_session_summaries(summary_workspace),
            client.workspace_info(&ws_str),
        );
        let models = models.unwrap_or_default();
        // 一个模型都没有 = 还没配供应商（首次运行/配置被清）：走引导路径
        let models_missing = models.is_empty();
        let all = summaries.unwrap_or_default();
        let ws_info = ws_info.unwrap_or_default();

        // 接续校验（项目锚定，对齐 Codex resume 语义）：
        // ① 同项目且上次会话仍在 → 接续；② 否则该项目最近会话；③ 都没有 → 新建（绑定目录）。
        // 换目录启动不再串到别的项目的会话。
        let state = session_ops::load_tui_state();
        let resume_id = if start_in_session_picker {
            None
        } else if state.workspace.as_deref() == Some(ws_str.as_str()) {
            all.iter()
                .find(|s| s.id == state.last_session_id)
                .map(|s| s.id.clone())
        } else {
            None
        }
        .or_else(|| {
            all.iter()
                .find(|s| s.workspace.as_deref() == Some(ws_str.as_str()))
                .map(|s| s.id.clone())
        });

        // 恢复会话时一并取回该会话的模型（会话级覆盖可能不同于全局默认）——
        // 否则顶部芯片显示的是全局默认，看起来「模型没保住」
        // 主 agent 快照顺带留一份：重启后「哪一轮还在跑 / 谁在等审批」只有它说得清
        let mut live_agent = None;
        let (session_id, resumed_history, resumed_model, resumed_roster) = match resume_id {
            Some(id) => {
                let snapshot = client.subscribe_session(&id).await.ok();
                live_agent = snapshot
                    .as_ref()
                    .map(|snapshot| snapshot.main_agent.clone());
                let history = snapshot
                    .as_ref()
                    .map(session_ops::snapshot_history)
                    .unwrap_or_default();
                let resumed_model = snapshot
                    .as_ref()
                    .map(|snapshot| snapshot.main_agent.config.model.clone())
                    .unwrap_or_default();
                let resumed_roster = snapshot.as_ref().map(|snapshot| snapshot.roster.clone());
                session_ops::save_tui_state(
                    &id,
                    &ws_str,
                    &state.command_stats,
                    &state.history,
                    &state.theme,
                ); // 启动路径：state 尚未挂到 App，直接调函数
                (id, history, resumed_model, resumed_roster)
            }
            None if start_in_session_picker => (
                String::new(),
                wem_protocol::agent::snapshot::AgentHistoryPage::default(),
                model.clone(),
                None,
            ),
            // 没有供应商就建不了会话：不自动建（建了也只会失败空转），
            // 由下面的首次引导把用户送进设置界面
            None if models_missing => (
                String::new(),
                wem_protocol::agent::snapshot::AgentHistoryPage::default(),
                model.clone(),
                None,
            ),
            None => {
                let opts = wem_protocol::agent::session::CreateSessionRequest {
                    model: Some(model.clone()),
                    working_dir: Some(ws_str.clone()),
                    ..Default::default()
                };
                let id = client.create_session(Some(opts)).await.unwrap_or_default();
                if id.is_empty() {
                    // 创建失败静默空 id 会把后续所有请求打到无效会话——显式提示
                    eprintln!("创建会话失败（daemon 是否在线？稍后重试）");
                }
                session_ops::save_tui_state(
                    &id,
                    &ws_str,
                    &state.command_stats,
                    &state.history,
                    &state.theme,
                );
                (
                    id,
                    wem_protocol::agent::snapshot::AgentHistoryPage::default(),
                    model.clone(),
                    None,
                )
            }
        };
        // 会话模型为空（旧数据无 Meta）时退回全局默认，别让芯片空着
        let resumed_model = if resumed_model.is_empty() {
            model.clone()
        } else {
            resumed_model
        };
        let history_window = session_ops::HistoryWindow::from_page(&resumed_history);
        let resumed_entries = history_window.entries();
        let restored_truncated =
            history_window.has_older() || history_window.remote_cursor().is_some();

        // 事件推送按会话过滤：启动即设焦点（接续场景不发消息也能收到
        // roster 推送与系统通知）
        if !session_id.is_empty() {
            client.set_focus(&session_id);
        }

        let mut chat = ChatState::new();
        chat.set_entries(resumed_entries);
        if !chat.entries.is_empty() {
            chat.push_entry(ChatEntry::SystemInfo {
                text: "✓ 已接续上次会话（/new 开新会话）".into(),
            });
        }

        // 输入历史从本地状态恢复（Ctrl+R 历史搜索跨启动可用）
        let mut input = InputState::new();
        input.history = state.history;

        let mut picker = OverlayState::new();
        if start_in_session_picker {
            picker.selected = 0;
        }
        let mut landing_state = LandingState::new();
        landing_state.sessions = all;
        let mut units = UnitsState::new();
        if let Some(roster) = resumed_roster {
            units.apply_roster(roster);
        }

        let mut app = Self {
            input,
            main: ChatView {
                chat,
                scroll: ScrollState::new(),
            },
            history_window,
            agent: AgentComm::new(client, models, session_id),
            picker,
            context_view: ContextViewState::default(),
            landing_state,
            landing: start_in_session_picker,
            units,
            config_form: config_form::ConfigFormState::new(),
            command_stats: state.command_stats,
            env: EnvInfo::new(resumed_model, working_dir, ws_info, state.theme),
            async_state: async_ops::AsyncState::default(),
            phase: AppPhase::Idle,
            running: true,
            tick_frame: 0,
            run_started: None,
            last_activity: std::time::Instant::now(),
            toast: restored_truncated.then(|| {
                (
                    "已显示最近记录；向上滚动继续加载更早历史".into(),
                    std::time::Instant::now(),
                )
            }),
            quit_armed_at: None,
            needs_redraw: true,
            cursor_pos: None,
            input_focused: false,
            input_area: ratatui::layout::Rect::default(),
            input_drag: false,
            mouse_down: None,
            custom_commands: Vec::new(),
            custom_cmds_sig: Vec::new(),
            custom_cmds_checked_at: None,
        };
        // 启动即对齐挂起交互与运行状态：TUI 重启时 daemon 里的那一轮可能还在
        // 跑、可能正等着审批——这些现场的事件在重启前就到过了，只有快照还带着
        // 它们（不订主事件流时连后续变化都收不到，见 AgentComm::new）
        if let Some(agent) = live_agent {
            app.restore_live_state(&agent);
        }
        // 首次运行引导：说明缺什么、去哪配，直接打开设置视图（落地页时只
        // 给提示——列表里还有旧会话可选，别一上来就盖满整页）
        if models_missing {
            app.main.chat.push_entry(ChatEntry::SystemInfo {
                text: "还没有配置供应商：按 a 新增一个（id / 接口地址 / API key），\
                       r 从服务商拉取模型，s 保存后即可开始对话"
                    .into(),
            });
            app.toast = Some((
                "首次使用：先添加一个供应商".into(),
                std::time::Instant::now(),
            ));
            if !start_in_session_picker {
                app.request_open_config_form();
            }
        }
        app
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
                if wem_protocol::agent::message::ContentBlock::image_media_type(&s).is_some()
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

        let (text, atts) =
            split_image_refs("看这张 @shot.png 是报错\n第二行 @notes.txt 保留", &dir);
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
