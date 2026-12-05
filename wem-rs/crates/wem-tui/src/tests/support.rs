//! 测试支撑（仅测试编译）
//!
//! 渲染层与状态层的测试都需要一个可用的 App：这里用 MemoryDaemon（内存
//! 实现）构造，测试不连网。放在共用模块里，免得每个测试文件各抄一份。

use std::collections::HashMap;
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use wem_agent::agent::hook::HookEngine;
use wem_agent::agent::sessions::{SessionRegistry, SessionRegistryConfig};
use wem_agent::agent::tools::ToolRegistry;
use wem_agent::repo::init_memory_db;
use wem_agent_core::model::{ModelInfo, ModelRegistry, ProviderInfo, WireApi};
use wem_protocol::wire::agent::event::{QuestionOption, UserQuestion};
use wem_protocol::wire::agent::session::{RosterEntry, SessionRoster};

use crate::app::App;
use crate::app::root::agent_comm::PendingQuestionCtx;
use crate::daemon_api::DaemonApi;
use crate::tests::MemoryDaemon;

/// 本进程的 WEM_DATA_ROOT 与家目录（USERPROFILE / HOME）指到同一个独占临时目录：
/// 界面测试不再读写真实的开发数据根（exe 往上找 .git 得到的那份 .wem_develop——
/// 开发者的 tui-state.json、命令文件、会话目录都在里面，测试按键走到保存路径会
/// 把它覆盖掉），也不在真实家目录里建 ~/.wem。
///
/// 家目录必须一起搬：WEM_DATA_ROOT 管不到它，全局助手的工作区（~/.wem/workspace）
/// 与全局权限配置直接读家目录。
///
/// 触碰数据根之前必须调用：App::new 一进去就读 tui-state.json，环境变量是
/// 进程级的，晚一步就已经读到了。目录不删——静态量在进程退出时不跑析构，能
/// 覆盖整个测试进程生命周期的只有不删；名字带前缀，垃圾一眼认得出。
pub(crate) fn init_test_data_root() {
    static DATA_ROOT: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    DATA_ROOT.get_or_init(|| {
        let dir = tempfile::Builder::new()
            .prefix("wem-test-")
            .tempdir()
            .expect("系统临时目录不可用，测试无法隔离数据根");
        // SAFETY: 只在第一次进入时写一次，此后不再修改；进程内并发读安全
        unsafe {
            std::env::set_var("WEM_DATA_ROOT", dir.path());
            // ~ 只认这两个变量（Windows 优先 USERPROFILE），家目录跟着搬
            std::env::set_var("USERPROFILE", dir.path());
            std::env::set_var("HOME", dir.path());
        }
        dir
    });
}

/// 内存 App（MemoryDaemon + 内存库）：所有 UI 测试的起点
pub(crate) async fn test_app() -> App {
    test_app_mode(false).await
}

/// 名册行夹具：agent_id 指向自身，name/summary 留空（要断言的测试自己填）
pub(crate) fn roster_entry(id: &str, status: &str) -> RosterEntry {
    RosterEntry {
        id: id.into(),
        agent_id: Some(id.into()),
        name: String::new(),
        summary: String::new(),
        status: status.into(),
        model: "test".into(),
        running_tasks: 0,
    }
}

/// 名册夹具：主 agent（idle）+ 运行中的子 agent + 归属主 agent 的任务
pub(crate) fn roster_with(subs: &[&str], tasks: &[&str]) -> SessionRoster {
    SessionRoster {
        main_agent: roster_entry("main", "idle"),
        sub_agents: subs.iter().map(|id| roster_entry(id, "running")).collect(),
        tasks: tasks
            .iter()
            .map(|id| {
                let mut task = roster_entry(id, "running");
                task.agent_id = Some("main".into());
                task
            })
            .collect(),
    }
}

/// 启动页测试：不自动恢复或新建，直接打开当前文件夹会话列表
pub(crate) async fn test_app_with_session_picker() -> App {
    test_app_mode(true).await
}

async fn test_app_mode(start_in_session_picker: bool) -> App {
    init_test_data_root();
    let db = init_memory_db();
    let provider = wem_agent_core::provider::ProviderConfig {
        wire: WireApi::Chat,
        api_key: "k".into(),
        base_url: "http://localhost".into(),
        model: "test".into(),
        max_tokens: 1000,
        http_headers: HashMap::new(),
        temperature: None,
        reasoning_effort: None,
        thinking_enabled: None,
        thinking_budget: None,
        vision_models: Default::default(),
        allow_empty_signature: false,
        no_vision_text: Some("<no-vision>".into()),
    };
    let info = ProviderInfo {
        id: "test".into(),
        name: "test".into(),
        base_url: "http://localhost".into(),
        wire: WireApi::Chat,
        api_key: None,
        env_key: None,
        reasoning_effort: None,
        thinking_enabled: None,
        thinking_budget: None,
        max_tokens: None,
        temperature: None,
        http_headers: HashMap::new(),
        env_http_headers: HashMap::new(),
        models: vec![ModelInfo::Id("test".into())],
        allow_empty_signature: false,
    };
    let registry = ModelRegistry::from_providers(vec![(provider, info)], "test".into())
        .expect("test registry");
    let runtime = Arc::new(SessionRegistry::with_db(
        db,
        SessionRegistryConfig {
            max_sub_agents: 4,
            ..Default::default()
        },
        registry,
        ToolRegistry::new(),
        HookEngine::new(vec![]),
    ));
    let daemon: Arc<dyn DaemonApi> = Arc::new(MemoryDaemon::new(runtime));
    let client = daemon.clone();
    let mut app = App::new(
        daemon,
        "test".into(),
        // 工作目录只是「当前文件夹」的标识（自定义命令的锚点、会话归属、状态栏
        // 显示），测试不往它里面落文件，所以借系统临时目录即可，不必为它管生命周期
        std::env::temp_dir(),
        start_in_session_picker,
    )
    .await;
    // 界面启动不再自动建会话（真实行为：第一句话才建）。启动页的测试要的就是「还没进
    // 会话」这个状态，其余测试都在「已经在会话里」的前提下断言，所以这里替它们建好。
    if !start_in_session_picker && app.agent.session_id.is_empty() {
        let session_id = client
            .create_session(None)
            .await
            .expect("内存内核建会话只会在配置有问题时失败");
        app.agent.client.set_focus(&session_id);
        app.agent.session_id = session_id;
    }
    app
}

/// 裸键事件（无修饰键）：测试里写 key(KeyCode::Esc) 比 KeyEvent::from 短
pub(crate) fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::from(code)
}

/// Ctrl 组合键事件（readline 那批快捷键）
pub(crate) fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

/// 提问浮层样本：两题（题 0 单选 2 选项，题 1 多选 3 选项）——
/// 单选 / 多选 / 「其它」三种形态在一份样本里都能测
pub(crate) fn question_ctx() -> PendingQuestionCtx {
    let mkq = |id: &str, n: usize, multi: bool| UserQuestion {
        id: id.into(),
        header: id.into(),
        question: format!("{id}?"),
        detail: None,
        options: (0..n)
            .map(|i| QuestionOption {
                label: format!("o{i}"),
                description: String::new(),
            })
            .collect(),
        multi_select: multi,
    };
    let questions = vec![mkq("a", 2, false), mkq("b", 3, true)];
    PendingQuestionCtx {
        selected: vec![Vec::new(); questions.len()],
        custom: vec![None; questions.len()],
        questions,
        current: 0,
        cursor: 0,
        typing: false,
        auto_resolution_ms: None,
        auto_resolve_at: None,
        interacted: false,
        submitted: None,
        confirm_armed: false,
    }
}

/// 记录后端：把 ratatui 对终端的光标指令记下来（TestBackend 不记录光标，
/// 而「帧里有没有光标位置」正是输入框焦点唯一的可见证据）
pub(crate) struct CursorRecorder {
    size: ratatui::layout::Size,
    /// 本帧最后一次光标指令：Some(Some(pos)) = 位置，Some(None) = 隐藏
    pub(crate) show: Option<ratatui::layout::Position>,
    pub(crate) hide_count: usize,
    pub(crate) show_count: usize,
    shown: bool,
}

impl CursorRecorder {
    pub(crate) fn new(width: u16, height: u16) -> Self {
        Self {
            size: ratatui::layout::Size { width, height },
            show: None,
            hide_count: 0,
            show_count: 0,
            shown: false,
        }
    }

    /// 上一帧结束后光标是否可见
    pub(crate) fn visible(&self) -> bool {
        self.shown
    }
}

impl ratatui::backend::Backend for CursorRecorder {
    type Error = std::io::Error;

    fn draw<'a, I>(&mut self, _content: I) -> Result<(), Self::Error>
    where
        I: Iterator<Item = (u16, u16, &'a ratatui::buffer::Cell)>,
    {
        Ok(())
    }

    fn hide_cursor(&mut self) -> Result<(), Self::Error> {
        self.hide_count += 1;
        self.shown = false;
        self.show = None;
        Ok(())
    }

    fn show_cursor(&mut self) -> Result<(), Self::Error> {
        self.show_count += 1;
        self.shown = true;
        Ok(())
    }

    fn get_cursor_position(&mut self) -> Result<ratatui::layout::Position, Self::Error> {
        Ok(self
            .show
            .unwrap_or(ratatui::layout::Position { x: 0, y: 0 }))
    }

    fn set_cursor_position<P: Into<ratatui::layout::Position>>(
        &mut self,
        position: P,
    ) -> Result<(), Self::Error> {
        self.show = Some(position.into());
        Ok(())
    }

    fn clear(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    fn clear_region(
        &mut self,
        _clear_type: ratatui::backend::ClearType,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    fn size(&self) -> Result<ratatui::layout::Size, Self::Error> {
        Ok(self.size)
    }

    fn window_size(&mut self) -> Result<ratatui::backend::WindowSize, Self::Error> {
        Ok(ratatui::backend::WindowSize {
            columns_rows: self.size,
            pixels: self.size,
        })
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }
}
