//! 会话的端到端场景测试：从一句话进入，到工具执行、压缩、收尾，横跨多个模块。
//!
//! mock provider 按脚本吐事件（文本 / 工具调用 / 错误），装配完整
//! SessionRegistry（内存 DB + mock 路由 + 真实工具集），从 start_chat 起步
//! 观察全链路：工具调用执行 → 结果回灌 → 收尾；超窗压缩重发；断流保全。
//! 这些路径横跨 loop / executor / context / provider 四域，单测无覆盖。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::{StreamExt, stream};

use wem_agent::agent::sessions::{SessionRegistry, SessionRegistryConfig};
use wem_agent_core::model::ModelRegistry;
use wem_agent_core::provider::{
    GenerationEvent, GenerationEventStream, GenerationStream, Provider, ProviderConfig,
    ProviderError,
};
use wem_agent_core::vocabulary::Usage;

// ─── 测试隔离 ─────────────────────────────────────────────────

/// 本进程的 WEM_DATA_ROOT 与家目录（USERPROFILE / HOME）指到同一个独占临时目录：
/// 这些用例真的会跑工具、存快照，产物不该落进开发者那份真实数据根（仓库旁的
/// .wem_develop）。家目录必须一起搬：WEM_DATA_ROOT 管不到它，全局助手的工作区
/// （~/.wem/workspace）直接读家目录。
///
/// 集成测试拿不到 lib 的 #[cfg(test)] 模块，所以这里自备一份；环境变量是
/// 进程级的，必须在建第一个会话之前设置。目录不删：静态量在进程退出时不跑
/// 析构，能覆盖整个测试进程生命周期的只有不删——名字带前缀，垃圾一眼认得出。
fn isolate_data_root() {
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

// ─── Mock provider（按脚本吐事件）─────────────────────────────

enum Step {
    /// 一整段文本 + Done
    Text(String),
    /// 一次工具调用（Begin/Delta/End）+ Done
    ToolCall {
        name: String,
        args: serde_json::Value,
    },
    /// 一次工具调用，参数给原始串（模拟模型吐出的非法 JSON：尾巴脏 / 双编码）
    ToolCallRaw { name: String, args_json: String },
    /// 建立阶段失败
    Fail(ProviderError),
    /// 流中途断（吐了一段文本后 Err）
    BrokenStream(String),
    /// 先等待再吐文本：给测试留出「轮次仍在跑」的窗口（排队 / 中断场景）
    Sleep(Duration, String),
}

struct MockProvider {
    steps: Mutex<VecDeque<Step>>,
    /// 每次 stream 调用收到的消息数（断言重发次数与重发时的上下文变化）
    call_log: Mutex<Vec<usize>>,
}

impl MockProvider {
    fn new(steps: Vec<Step>) -> Self {
        Self {
            steps: Mutex::new(steps.into()),
            call_log: Mutex::new(Vec::new()),
        }
    }
    fn call_count(&self) -> usize {
        self.call_log.lock().unwrap().len()
    }
}

#[async_trait]
impl Provider for MockProvider {
    async fn stream_generation(
        &self,
        _system: &str,
        messages: &[wem_agent_core::vocabulary::ProviderMessage],
        _tools: &[wem_agent_core::provider::ToolDef],
    ) -> Result<GenerationStream, ProviderError> {
        self.call_log.lock().unwrap().push(messages.len());
        let step = self.steps.lock().unwrap().pop_front();
        let done = || {
            Ok(GenerationEvent::Done {
                usage: Usage {
                    input_tokens: 10,
                    output_tokens: 5,
                    ..Default::default()
                },
            })
        };
        let stream: GenerationEventStream = match step {
            Some(Step::Fail(e)) => return Err(e),
            Some(Step::Text(t)) => Box::pin(stream::iter(vec![
                Ok(GenerationEvent::TextDelta { text: t }),
                done(),
            ])),
            Some(Step::ToolCall { name, args }) => Box::pin(stream::iter(vec![
                Ok(GenerationEvent::ToolCallBegin {
                    id: "call-1".into(),
                    name,
                }),
                Ok(GenerationEvent::ToolCallDelta {
                    id: "call-1".into(),
                    args_json: args.to_string(),
                }),
                Ok(GenerationEvent::ToolCallEnd { id: String::new() }),
                done(),
            ])),
            Some(Step::ToolCallRaw { name, args_json }) => Box::pin(stream::iter(vec![
                Ok(GenerationEvent::ToolCallBegin {
                    id: "call-1".into(),
                    name,
                }),
                Ok(GenerationEvent::ToolCallDelta {
                    id: "call-1".into(),
                    args_json,
                }),
                Ok(GenerationEvent::ToolCallEnd { id: String::new() }),
                done(),
            ])),
            Some(Step::BrokenStream(t)) => Box::pin(stream::iter(vec![
                Ok(GenerationEvent::TextDelta { text: t }),
                Err(ProviderError::StreamParse("connection reset".into())),
            ])),
            Some(Step::Sleep(delay, t)) => Box::pin(
                stream::once(async move {
                    tokio::time::sleep(delay).await;
                    t
                })
                .flat_map(move |text| {
                    stream::iter(vec![Ok(GenerationEvent::TextDelta { text }), done()])
                }),
            ),
            // 脚本耗尽：安静收尾（模型不再调用工具）
            None => Box::pin(stream::iter(vec![done()])),
        };
        Ok(GenerationStream::new(stream))
    }

    async fn complete_generation(
        &self,
        _system: &str,
        _messages: &[wem_agent_core::vocabulary::ProviderMessage],
        _tools: &[wem_agent_core::provider::ToolDef],
    ) -> Result<String, ProviderError> {
        // 压缩摘要的 mock 产出
        Ok("(mock compact summary)".to_string())
    }
}

// ─── 装配 ─────────────────────────────────────────────────────

fn build_hub(provider: Arc<MockProvider>) -> Arc<SessionRegistry> {
    build_hub_with_ctx(provider, None)
}

fn build_hub_with_ctx(provider: Arc<MockProvider>, ctx: Option<u32>) -> Arc<SessionRegistry> {
    build_hub_with_limits(provider, ctx, Default::default())
}

fn build_hub_with_limits(
    provider: Arc<MockProvider>,
    ctx: Option<u32>,
    limits: wem_agent::agent::context::ContextLimits,
) -> Arc<SessionRegistry> {
    build_hub_with_models(provider, &["mock-1"], ctx, limits)
}

/// 自定义模型清单的装配：models[0] 是默认模型（ctx = 每个模型声明的窗口）
fn build_hub_with_models(
    provider: Arc<MockProvider>,
    models: &[&str],
    ctx: Option<u32>,
    limits: wem_agent::agent::context::ContextLimits,
) -> Arc<SessionRegistry> {
    isolate_data_root();
    let mut info = wem_agent_core::model::ProviderInfo::blank("mock");
    info.models = models
        .iter()
        .map(|id| wem_agent_core::model::ModelInfo::Detailed {
            id: (*id).to_string(),
            vision: false,
            ctx,
        })
        .collect();
    let default_model = models.first().unwrap_or(&"mock-1").to_string();
    let registry = ModelRegistry::from_providers_with(
        vec![(ProviderConfig::default(), info)],
        default_model,
        Arc::new(move |_: &ProviderConfig| provider.clone() as Arc<dyn Provider>),
    )
    .expect("装配测试用的模型登记表");
    let db = wem_agent::repo::init_memory_db();
    let tools = wem_agent::agent::tools::ToolRegistry::new();
    let hooks = wem_agent::agent::hook::HookEngine::new(vec![]);
    Arc::new(SessionRegistry::with_db(
        db,
        SessionRegistryConfig {
            context_limits: limits,
            ..Default::default()
        },
        registry,
        tools,
        hooks,
    ))
}

#[tokio::test]
async fn context_snapshots_use_main_and_sub_agent_limits() {
    let provider = Arc::new(MockProvider::new(Vec::new()));
    let hub = build_hub_with_limits(
        provider,
        Some(200_000),
        wem_agent::agent::context::ContextLimits {
            main_max_tokens: Some(120_000),
            sub_agent_max_tokens: Some(60_000),
        },
    );
    let (_dir, dir) = work_dir();
    let id = new_session(&hub, &dir);
    let session = hub.get_session(&id).expect("session");

    let main = session
        .context_view("main")
        .await
        .expect("main context snapshot");
    assert_eq!(main.usage.max, 120_000);

    let sub_id = session
        .spawn_sub_agent("inspect one file", None, Some("worker".into()))
        .await
        .expect("spawn sub agent");
    let sub = session
        .context_view(&sub_id)
        .await
        .expect("sub agent context snapshot");
    assert_eq!(sub.usage.max, 60_000);
}

/// 子 agent 换模型（额度耗尽时的救火通道）：按名字寻址切它自己的 config，
/// 主 agent 不受影响；roster 的 model 列显示实际生效的模型名；未注册的模型
/// 与不存在的 agent 都当场拒绝
#[tokio::test]
async fn set_agent_model_switches_one_sub_agent_and_roster_follows() {
    let provider = Arc::new(MockProvider::new(Vec::new()));
    let hub = build_hub_with_models(provider, &["mock-1", "mock-2"], None, Default::default());
    let (_dir, dir) = work_dir();
    let id = new_session(&hub, &dir);
    let session = hub.get_session(&id).expect("session");
    session
        .spawn_sub_agent("check one file", None, Some("worker".into()))
        .await
        .expect("spawn sub agent");

    // 出生时继承会话配置：两行都是 mock-1（生效模型名已收敛，不是空串）
    let before = session.roster().await;
    assert_eq!(before.main_agent.model, "mock-1");
    assert_eq!(before.sub_agents[0].model, "mock-1");

    session
        .set_agent_model(Some("worker"), "mock-2".into())
        .await
        .expect("切子 agent 模型");
    let after = session.roster().await;
    assert_eq!(after.sub_agents[0].model, "mock-2", "子 agent 行跟着换");
    assert_eq!(after.main_agent.model, "mock-1", "主 agent 不受影响");

    // 未注册的模型不落配置（否则之后每轮都是「模型未注册」的失败轮）
    assert!(
        session
            .set_agent_model(Some("worker"), "ghost-model".into())
            .await
            .is_err()
    );
    assert!(
        session
            .set_agent_model(Some("nobody"), "mock-2".into())
            .await
            .is_err(),
        "找不到的 agent 要报错，而不是静默改成主 agent"
    );

    // 缺省 = 主 agent
    session
        .set_agent_model(None, "mock-2".into())
        .await
        .expect("主 agent 模型");
    assert_eq!(session.roster().await.main_agent.model, "mock-2");
}

#[tokio::test]
async fn sub_agent_sends_complete_report_through_send_to_main() {
    use wem_agent::agent::runtime::AgentRunState;
    let report = format!(
        "COMPLETE SUB REPORT\n{}",
        "all details remain intact ".repeat(1_000)
    );
    let provider = Arc::new(MockProvider::new(vec![
        Step::Text(report.clone()),
        Step::ToolCall {
            name: "send_to_main".into(),
            args: serde_json::json!({"message": report}),
        },
        Step::Text("done".into()),
    ]));
    let hub = build_hub(provider.clone());
    let (_dir, dir) = work_dir();
    let id = new_session(&hub, &dir);
    let mut events = session_events(&hub, &id);
    let session = hub.get_session(&id).expect("session");
    let sub_id = session
        .spawn_sub_agent("inspect and report", None, Some("reporter".into()))
        .await
        .expect("spawn sub agent");

    // 汇报经队列注入主 agent：到达信号是 InputQueued（排队区/消息投影的
    // 唯一显示路）。同一事实不允许第二条显示路——SystemNotice 里再出现
    // 汇报内容就是双显回归
    let mut saw_complete_report = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        let Ok(event) = tokio::time::timeout_at(deadline, events.recv()).await else {
            break;
        };
        let event = event.expect("event channel open");
        match event.update {
            wem_agent::agent::events::AgentUpdate::SystemNotice { text } => {
                assert!(!text.contains(&report), "汇报不应再经 SystemNotice 双显");
                assert!(
                    !text.contains("完成，转入待机"),
                    "no synthetic completion notice"
                );
            }
            wem_agent::agent::events::AgentUpdate::InputQueued { text, source, .. }
                if matches!(
                    source,
                    wem_agent::agent::inbox::InboundSource::SubAgent { .. }
                ) && text.contains(&report) =>
            {
                saw_complete_report = true;
                break;
            }
            _ => {}
        }
    }
    assert!(
        saw_complete_report,
        "the complete report should reach the main agent"
    );

    // 报过之后，子 agent 走到结束时不再被催：这一轮正常收尾，而不是又被要求回报
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let state = loop {
        let state = session
            .agent_snapshot(&sub_id, None, 1)
            .await
            .expect("子 agent 应留在成员表")
            .run_state;
        if matches!(state, Some(AgentRunState::Idle | AgentRunState::Error)) {
            break state;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "子 agent 的一轮没有结束，状态 {state:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    assert!(
        matches!(state, Some(AgentRunState::Idle)),
        "报过的子 agent 应正常收尾，实际 {state:?}"
    );
}

/// 回归：会话的 allowed_tools 里存的是改名前的旧名（老会话持久化了当时
/// 的工具集快照，写的是 file_read），子 agent 派发时继承它。修复前求交按字面
/// 比较，旧名对不上规范名被静默剔除，子 agent 拿不到读文件工具——实测八个
/// 子 agent 里五个因此绕过 apply_patch 的读前守卫，改用 shell 直接改文件。
/// 这里走完整链路验证：真读一个文件，工具结果不是错误。
#[tokio::test]
async fn sub_agent_with_stale_allowlist_can_actually_read_files() {
    let (_dir, dir) = work_dir();
    std::fs::write(dir.join("probe.txt"), "PROBE-CONTENT\n").expect("probe file");
    let provider = Arc::new(MockProvider::new(vec![
        Step::ToolCall {
            name: "read_file".into(),
            args: serde_json::json!({"files": [{"path": "probe.txt"}]}),
        },
        Step::ToolCall {
            name: "send_to_main".into(),
            args: serde_json::json!({"message": "read ok"}),
        },
    ]));
    let hub = build_hub(provider.clone());
    // 老会话的白名单：改名前的写法
    let id = hub
        .create_session(wem_agent::agent::config::AgentConfig {
            model: "mock-1".to_string(),
            working_dir: dir.clone(),
            allowed_tools: vec!["file_read".to_string()],
            ..Default::default()
        })
        .expect("create session");
    let session = hub.get_session(&id).expect("session");
    let sub_id = session
        .spawn_sub_agent("read the probe file", None, None)
        .await
        .expect("spawn sub agent");
    // 工具调用事件走该 agent 自己的流（订阅哪个 agent 就只收哪个），
    // 不能订会话主流——子 agent 的事件不进主 agent 的频道
    let mut events = hub
        .subscribe_agent_events(&id, &sub_id)
        .await
        .expect("sub agent event stream");

    // 读文件成功 = 该工具的调用结果不标红；工具不存在时执行器回错误结果
    let mut read_ok = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        let Ok(event) = tokio::time::timeout_at(deadline, events.recv()).await else {
            break;
        };
        if let wem_agent::agent::events::AgentUpdate::ToolCallEnd { is_error, .. } =
            event.expect("event channel open").update
        {
            assert!(!is_error, "旧白名单下 read_file 应可执行，而不是回错误结果");
            read_ok = true;
            break;
        }
    }
    assert!(read_ok, "子 agent 应该真的执行了一次工具调用");
}

/// 子 agent run 半途失败（provider 硬错）且从未 send_to_main：主 agent 必须
/// 收到讣告——失败静默时父侧只能靠人肉发现「没回话」，spawn 的「结果会
/// 到达」承诺在失败路径落空
#[tokio::test]
async fn failed_sub_agent_notifies_main() {
    let provider = Arc::new(MockProvider::new(vec![
        Step::Text("干了一半".into()),
        // 400 不重试、不走超窗恢复：run 直接判死
        Step::Fail(ProviderError::Api {
            status: 400,
            message: "bad request".into(),
            retry_after_ms: None,
        }),
    ]));
    let hub = build_hub(provider.clone());
    let (_dir, dir) = work_dir();
    let id = new_session(&hub, &dir);
    let mut events = session_events(&hub, &id);
    let session = hub.get_session(&id).expect("session");
    session
        .spawn_sub_agent("review the repo", None, Some("评审".into()))
        .await
        .expect("spawn sub agent");
    // 名字是寻址键：撞上主 agent 的 id 时，造人路径直接拒（不留同名影子）
    let error = session
        .spawn_sub_agent("shadow", None, Some("main".into()))
        .await
        .expect_err("名字不能撞主 agent");
    assert!(error.contains("主 agent"), "{error}");

    let mut saw_failure_notice = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        let Ok(event) = tokio::time::timeout_at(deadline, events.recv()).await else {
            break;
        };
        let event = event.expect("event channel open");
        match event.update {
            wem_agent::agent::events::AgentUpdate::InputQueued { text, source, .. }
                if matches!(
                    source,
                    wem_agent::agent::inbox::InboundSource::SubAgent { .. }
                ) && text.contains("run 失败，任务未完成") =>
            {
                saw_failure_notice = true;
                break;
            }
            _ => {}
        }
    }
    assert!(
        saw_failure_notice,
        "未汇报的失败应经通知路送达主 agent（含原因与后续动作提示）"
    );
}

/// 每个用例一份独占工作目录：不拼固定名字，跑完随 TempDir 删除。
/// 返回 (目录本体, 路径)：目录本体必须绑到变量上活到用例结尾
fn work_dir() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("系统临时目录不可用");
    let path = dir.path().to_path_buf();
    (dir, path)
}

fn new_session(hub: &Arc<SessionRegistry>, dir: &std::path::Path) -> String {
    hub.create_session(wem_agent::agent::config::AgentConfig {
        model: "mock-1".to_string(),
        working_dir: dir.to_path_buf(),
        ..Default::default()
    })
    .expect("create session")
}

/// 收事件直到收口信号 RunSettled（失败路径同样发它，Error 只带原因）；
/// 返回 (是否见工具完成, 全文, 是否见错误)
async fn drain_until_settled(
    events: &mut tokio::sync::broadcast::Receiver<wem_agent::agent::event_stream::SequencedUpdate>,
    timeout_secs: u64,
) -> (bool, String, Option<String>) {
    let mut tool_done = false;
    let mut text = String::new();
    let mut error = None;
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(timeout_secs), events.recv())
            .await
            .expect("事件通道超时（应为 RunSettled 收口）")
            .expect("广播通道关闭");
        match ev.update {
            wem_agent::agent::events::AgentUpdate::ToolCallEnd { .. } => tool_done = true,
            wem_agent::agent::events::AgentUpdate::TextDelta { text: t } => text.push_str(&t),
            wem_agent::agent::events::AgentUpdate::RunSettled { .. } => break,
            wem_agent::agent::events::AgentUpdate::Error { message } => {
                // Error 只是原因：收口信号随后就到，继续读到 RunSettled
                error = Some(message);
            }
            _ => {}
        }
    }
    (tool_done, text, error)
}

/// 订阅一个会话主 agent 的实时事件，走对外的那条路：取事件流再订阅
fn session_events(
    hub: &SessionRegistry,
    id: &str,
) -> tokio::sync::broadcast::Receiver<wem_agent::agent::event_stream::SequencedUpdate> {
    hub.get_event_sender(id)
        .expect("session events")
        .subscribe()
}

// ─── 场景 ─────────────────────────────────────────────────────

/// 首次进入会话时，MessageView 必须已经使用模型声明的预算，而不是等到
/// 第一轮组装后才从 200k 默认值校正；恢复的消息也必须立即计入估算。
#[tokio::test]
async fn first_context_snapshot_uses_model_budget_and_restored_usage() {
    let (_dir, dir) = work_dir();
    let provider = Arc::new(MockProvider::new(vec![Step::Text("答复".into())]));
    let hub = build_hub_with_ctx(provider, Some(123_456));
    let id = new_session(&hub, &dir);
    let session = hub.get_session(&id).unwrap();

    let initial = session.context_view("main").await.unwrap();
    assert_eq!(initial.usage.max, 123_456);
    assert!(initial.usage.system_tokens > 0);
    assert!(initial.usage.tools_tokens > 0);
    assert_eq!(initial.usage.messages_tokens, 0);

    // 留下一轮真实的对话：一条用户消息、一条回复
    let mut events = session_events(&hub, &id);
    hub.start_chat_stream(
        &id,
        "恢复后应立即计入上下文用量".into(),
        None,
        None,
        Vec::new(),
    )
    .await
    .unwrap();
    let (_, _, error) = drain_until_settled(&mut events, 15).await;
    assert!(error.is_none(), "{error:?}");
    assert!(hub.unload_session(&id).await);
    assert!(hub.load_session(&id).await);

    let restored = hub
        .get_session(&id)
        .unwrap()
        .context_view("main")
        .await
        .unwrap();
    assert_eq!(restored.usage.max, 123_456);
    assert!(restored.usage.messages_tokens > 0);

    std::fs::remove_dir_all(dir).ok();
    std::fs::remove_dir_all(wem_layout::session_dir(&id)).ok();
}

/// 闲置卸载之后接着聊：会话换出内存，下一条消息把它从库重建。订阅者不断、
/// 纪元不变，两轮的问答都还在历史里
#[tokio::test]
async fn an_idle_unloaded_session_reloads_and_continues_the_conversation() {
    use std::time::Duration;
    use wem_agent::repo::session_repo::HistoryEntry;

    let (_dir, dir) = work_dir();
    let provider = Arc::new(MockProvider::new(vec![
        Step::Text("第一轮答复".into()),
        Step::Text("第二轮答复".into()),
    ]));
    let hub = build_hub(provider.clone());
    let id = new_session(&hub, &dir);
    let mut events = session_events(&hub, &id);
    let epoch = hub.get_event_sender(&id).unwrap().epoch().to_string();

    hub.start_chat_stream(&id, "第一问".into(), None, None, Vec::new())
        .await
        .unwrap();
    let (_, text, error) = drain_until_settled(&mut events, 15).await;
    assert!(error.is_none(), "不应有错误: {error:?}");
    assert!(text.contains("第一轮答复"), "第一轮答复应到达: {text:?}");

    // 第一轮收尾之后会话没有活：闲置门放行，runtime 换出内存
    assert_eq!(hub.unload_idle_sessions(Duration::ZERO).await, 1);
    assert!(hub.get_session(&id).is_none(), "会话表不再持有它的 runtime");

    // 再来一句：按需从库重建。订阅者还是卸载前那一个，纪元不变
    hub.start_chat_stream(&id, "第二问".into(), None, None, Vec::new())
        .await
        .unwrap();
    assert_eq!(
        hub.get_event_sender(&id).unwrap().epoch(),
        epoch,
        "重建认领停泊的通道"
    );
    let (_, text, error) = drain_until_settled(&mut events, 15).await;
    assert!(error.is_none(), "不应有错误: {error:?}");
    assert!(
        text.contains("第二轮答复"),
        "重建之后应从卸载前的订阅继续收到答复: {text:?}"
    );
    assert_eq!(provider.call_count(), 2, "两轮各一次模型调用");

    // 历史还在：两问两答都能翻到
    let page = hub
        .agent_history(&id, "main", None, 100)
        .await
        .expect("历史分页");
    let texts: Vec<String> = page
        .entries
        .iter()
        .filter_map(|entry| match entry {
            HistoryEntry::Message { message, .. } => message.text_content().map(str::to_string),
            _ => None,
        })
        .collect();
    for expected in ["第一问", "第一轮答复", "第二问", "第二轮答复"] {
        assert!(
            texts.iter().any(|text| text == expected),
            "历史里应有 {expected}: {texts:?}"
        );
    }

    std::fs::remove_dir_all(dir).ok();
    std::fs::remove_dir_all(wem_layout::session_dir(&id)).ok();
}

/// 压缩过的会话闲置卸载再重建：模型视图从折叠下界装载，与卸载前内存里的那份
/// 逐条相同——重建不再读已被压缩掉的原始历史，视图却一字不差；界面历史照旧
/// 从全量读，被压缩掉的原文仍翻得到
#[tokio::test]
async fn a_compacted_session_rebuilds_the_same_context_from_the_fold_start() {
    use std::time::Duration;
    use wem_agent::agent::context::{ContextEntry, ContextView};
    use wem_agent::agent::ledger::MessageKind;

    let (_dir, dir) = work_dir();
    let provider = Arc::new(MockProvider::new(vec![
        Step::Text("第一轮答复".into()),
        Step::Text("第二轮答复".into()),
        Step::Text("第三轮答复".into()),
    ]));
    let hub = build_hub(provider.clone());
    let id = new_session(&hub, &dir);
    let mut events = session_events(&hub, &id);
    for i in 0..3 {
        hub.start_chat_stream(&id, format!("问题{i}"), None, None, Vec::new())
            .await
            .unwrap();
        let (_, _, error) = drain_until_settled(&mut events, 15).await;
        assert!(error.is_none(), "不应有错误: {error:?}");
    }
    let session = hub.get_session(&id).unwrap();
    session.force_compact().await.unwrap();

    // 模型视角的对话条目。环境注入随会话是否已有环境基线而变，不参与比较
    let conversation = |view: &ContextView| -> Vec<String> {
        view.context
            .entries
            .iter()
            .filter_map(|entry| match entry {
                ContextEntry::Message(message) if message.kind() != MessageKind::Environment => {
                    Some(format!("{message:?}"))
                }
                _ => None,
            })
            .collect()
    };
    let before = conversation(&session.context_view("main").await.unwrap());
    assert!(
        before
            .iter()
            .any(|message| message.contains("mock compact summary")),
        "前提：历史已压缩"
    );
    assert_eq!(before.len(), 5, "前提：压缩后视图 = 摘要 + 保留的 4 条尾部");

    assert_eq!(hub.unload_idle_sessions(Duration::ZERO).await, 1);
    assert!(hub.load_session(&id).await);
    let after = conversation(
        &hub.get_session(&id)
            .unwrap()
            .context_view("main")
            .await
            .unwrap(),
    );
    assert_eq!(after, before, "重建后的模型视图与卸载前逐条相同");

    // 界面历史照旧从全量读：被压缩掉的原文仍翻得到
    let page = hub
        .agent_history(&id, "main", None, 100)
        .await
        .expect("历史分页");
    let texts: Vec<String> = page
        .entries
        .iter()
        .filter_map(|entry| match entry {
            wem_agent::repo::session_repo::HistoryEntry::Message { message, .. } => {
                message.text_content().map(str::to_string)
            }
            _ => None,
        })
        .collect();
    assert!(
        texts.iter().any(|text| text == "问题0"),
        "压缩只影响模型视图，不影响界面历史: {texts:?}"
    );

    std::fs::remove_dir_all(dir).ok();
    std::fs::remove_dir_all(wem_layout::session_dir(&id)).ok();
}

/// 工具调用全链路：模型吐 read_file 调用 → 真实执行 → 结果回灌 → 模型收尾
#[tokio::test(flavor = "multi_thread")]
async fn tool_call_roundtrip_end_to_end() {
    let (_dir, dir) = work_dir();
    std::fs::write(dir.join("a.txt"), "hello-e2e").unwrap();

    let provider = Arc::new(MockProvider::new(vec![
        Step::ToolCall {
            name: "read_file".into(),
            args: serde_json::json!({"files": [{"path": "a.txt"}]}),
        },
        Step::Text("我已经读完了".into()),
    ]));
    let hub = build_hub(provider.clone());
    let id = new_session(&hub, &dir);
    let mut events = session_events(&hub, &id);
    hub.start_chat_stream(&id, "读文件".into(), None, None, Vec::new())
        .await
        .unwrap();

    let (tool_done, text, error) = drain_until_settled(&mut events, 15).await;
    assert!(error.is_none(), "不应有错误: {error:?}");
    assert!(tool_done, "应看到工具完成事件");
    assert!(text.contains("我已经读完了"), "模型续答应到达: {text:?}");
    // provider 被调用 2 次（工具步 + 收尾步）
    assert_eq!(provider.call_count(), 2, "工具调用后应续跑一步");
}

/// 参数鲁棒修复：模型给的参数串带多余尾巴（JSON 后跟说明文字）→ 取有效
/// 前缀照常执行，结果尾部附正确用法提示——一次本可执行的调用不判死
#[tokio::test(flavor = "multi_thread")]
async fn repaired_tool_args_execute_and_carry_usage_hint() {
    let (_dir, dir) = work_dir();
    std::fs::write(dir.join("a.txt"), "hello-repair").unwrap();

    let provider = Arc::new(MockProvider::new(vec![
        Step::ToolCallRaw {
            name: "read_file".into(),
            args_json: r#"{"files":[{"path":"a.txt"}]} 注意这是相对工作目录的路径"#.into(),
        },
        Step::Text("读完了".into()),
    ]));
    let hub = build_hub(provider.clone());
    let id = new_session(&hub, &dir);
    let mut events = session_events(&hub, &id);
    hub.start_chat_stream(&id, "读文件".into(), None, None, Vec::new())
        .await
        .unwrap();

    let mut result = String::new();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(15), events.recv())
            .await
            .expect("事件通道超时")
            .expect("广播通道关闭");
        match ev.update {
            wem_agent::agent::events::AgentUpdate::ToolCallEnd { result_summary, .. } => {
                result.push_str(&result_summary)
            }
            wem_agent::agent::events::AgentUpdate::RunSettled { .. } => break,
            wem_agent::agent::events::AgentUpdate::Error { message } => {
                panic!("不应有错误: {message}")
            }
            _ => {}
        }
    }
    assert!(
        result.contains("hello-repair"),
        "修复后的参数应真正执行: {result}"
    );
    assert!(
        result.contains("[hint]") && result.contains("正确用法"),
        "执行后应附正确用法提示: {result}"
    );
}

/// 名字兼容层：模型调 read（别名）给单数 path → 入口映射成 read_file、
/// 参数归一成 files[0]，照常执行；结果尾部回灌说明与正确用法。
/// 回归实拍：read 不在当前 agent 可用集合时只有最近邻建议、不执行
#[tokio::test(flavor = "multi_thread")]
async fn aliased_tool_name_and_args_execute_with_hint() {
    let (_dir, dir) = work_dir();
    std::fs::write(dir.join("a.txt"), "hello-alias").unwrap();

    let provider = Arc::new(MockProvider::new(vec![
        Step::ToolCall {
            name: "read".into(),
            args: serde_json::json!({"path": "a.txt"}),
        },
        Step::Text("读完了".into()),
    ]));
    let hub = build_hub(provider.clone());
    let id = new_session(&hub, &dir);
    let mut events = session_events(&hub, &id);
    hub.start_chat_stream(&id, "读文件".into(), None, None, Vec::new())
        .await
        .unwrap();

    let mut result = String::new();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(15), events.recv())
            .await
            .expect("事件通道超时")
            .expect("广播通道关闭");
        match ev.update {
            wem_agent::agent::events::AgentUpdate::ToolCallEnd { result_summary, .. } => {
                result.push_str(&result_summary)
            }
            wem_agent::agent::events::AgentUpdate::RunSettled { .. } => break,
            wem_agent::agent::events::AgentUpdate::Error { message } => {
                panic!("别名调用不应失败: {message}")
            }
            _ => {}
        }
    }
    assert!(
        result.contains("hello-alias"),
        "别名 read 应映射到 read_file 并真正执行: {result}"
    );
    assert!(
        result.contains("[hint]") && result.contains("read_file"),
        "执行后应回灌规范名说明: {result}"
    );
}

/// 中断后的队列契约：「等本轮结束」的消息由新一轮接力投递。
/// 回归实拍 bug——中断时这类条目既不投递也不作废，永远躺在队列里
///（「消息队列里老是一条消息不发出去」）：循环内的排干点只覆盖正常收尾，
/// 中断在到达它之前就退出了
#[tokio::test(flavor = "multi_thread")]
async fn queued_next_turn_input_is_delivered_after_abort() {
    let (_dir, dir) = work_dir();
    let provider = Arc::new(MockProvider::new(vec![
        // 第一轮跑得久一点，留出「运行中排队 + 中断」的窗口
        Step::Sleep(Duration::from_millis(400), "第一轮".into()),
        Step::Text("第二轮".into()),
    ]));
    let hub = build_hub(provider.clone());
    let id = new_session(&hub, &dir);
    let session = hub.get_session(&id).expect("session");

    session
        .start_chat("第一条".into(), None, None, Vec::new())
        .await
        .expect("起第一轮");
    // 让第一轮先跑起来（run 任务已 spawn 并进入模型调用）
    tokio::time::sleep(Duration::from_millis(80)).await;
    session
        .start_chat("排队消息".into(), None, None, Vec::new())
        .await
        .expect("忙碌时入队");
    assert_eq!(
        session.queued_inputs().await.len(),
        1,
        "忙碌时第二条应入队（等本轮结束）"
    );

    session.abort().await.expect("中断");

    // 中断后：异常出口把排队消息交给新一轮投递 → 第二次模型调用
    for _ in 0..200 {
        if provider.call_count() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        provider.call_count() >= 2,
        "中断后排队消息应由新一轮投递（实际模型调用 {} 次）",
        provider.call_count()
    );
    assert!(
        session.queued_inputs().await.is_empty(),
        "排队消息已投递，队列应清空"
    );
}

/// 超窗兜底：建立即报超长 → 填账 + 压缩 → 重发一次成功。
/// 先预热三轮把上下文撑过 compact 的最小消息数（keep_tail=4）
#[tokio::test(flavor = "multi_thread")]
async fn context_overflow_recovers_via_compaction() {
    let (_dir, dir) = work_dir();
    let provider = Arc::new(MockProvider::new(vec![
        Step::Text("第一轮".into()),
        Step::Text("第二轮".into()),
        Step::Text("第三轮".into()),
        Step::Fail(ProviderError::ContextTooLong {
            message: "prompt is too long: 210000 tokens".into(),
        }),
        Step::Text("恢复后的答复".into()),
    ]));
    let hub = build_hub(provider.clone());
    let id = new_session(&hub, &dir);
    let mut events = session_events(&hub, &id);
    for i in 0..3 {
        let prompt = format!("问题{i} {}", "x".repeat(60_000));
        hub.start_chat_stream(&id, prompt, None, None, Vec::new())
            .await
            .unwrap();
        let (_, _, err) = drain_until_settled(&mut events, 15).await;
        assert!(err.is_none(), "预热轮不应失败: {err:?}");
    }

    // 第四轮触发超长 → 恢复 → 重发
    hub.start_chat_stream(&id, "触发超窗".into(), None, None, Vec::new())
        .await
        .unwrap();
    let (_, text, error) = drain_until_settled(&mut events, 15).await;
    assert!(error.is_none(), "超窗应被兜底而非失败: {error:?}");
    assert!(
        text.contains("恢复后的答复"),
        "重发后的答复应到达: {text:?}"
    );
    // 3 轮预热 + 首败 + 压缩重发
    assert_eq!(provider.call_count(), 5, "应压缩后重发一次");
}

/// 断流保全：吐出部分文本后流断 → 部分内容落盘为 assistant 消息，
/// 轮次以可恢复错误收尾（不自动重放）
#[tokio::test(flavor = "multi_thread")]
async fn broken_stream_preserves_partial_output() {
    let (_dir, dir) = work_dir();
    let provider = Arc::new(MockProvider::new(vec![Step::BrokenStream(
        "部分内容".into(),
    )]));
    let hub = build_hub(provider.clone());
    let id = new_session(&hub, &dir);
    let mut events = session_events(&hub, &id);
    hub.start_chat_stream(&id, "hi".into(), None, None, Vec::new())
        .await
        .unwrap();

    let (_, _, error) = drain_until_settled(&mut events, 15).await;
    let err = error.expect("断流应以错误收尾");
    assert!(err.contains("已保留"), "错误文案应说明内容已保留: {err:?}");
    assert_eq!(provider.call_count(), 1, "有产出不重放");

    // 部分内容落盘：从会话历史里读回
    let messages = hub
        .get_session(&id)
        .expect("会话对象")
        .search_history("部分内容", 5);
    assert!(
        !messages.is_empty(),
        "已产出的部分文本应落盘（search 查得到）"
    );
}

/// 预算熔断：单次 Run token 预算超限 → 本轮暂停且提示可操作
#[tokio::test(flavor = "multi_thread")]
async fn budget_stops_the_run() {
    let (_dir, dir) = work_dir();
    let provider = Arc::new(MockProvider::new(vec![
        Step::Text("第一段".into()),
        Step::Text("第二段".into()),
    ]));
    let hub = build_hub(provider.clone());
    let id = hub
        .create_session(wem_agent::agent::config::AgentConfig {
            model: "mock-1".to_string(),
            working_dir: dir.clone(),
            budget_tokens: Some(5), // 每次调用 usage 10+5=15 > 5：第一步即超
            ..Default::default()
        })
        .expect("create session");
    let mut events = session_events(&hub, &id);
    hub.start_chat_stream(&id, "hi".into(), None, None, Vec::new())
        .await
        .unwrap();

    let (_, _, error) = drain_until_settled(&mut events, 15).await;
    let err = error.expect("超预算应暂停");
    assert!(err.contains("预算"), "错误应说明预算: {err:?}");
}

/// 会话快照必须携带上下文占用：TUI 的 ctx% 在重订阅（断线恢复 / 事件滞后
/// 触发的快照重取）时靠它回填——快照里 usage 为 0 会让状态栏显示 ctx 0%
/// （中断一轮后紧跟一次重订阅即会现形）
#[tokio::test(flavor = "multi_thread")]
async fn snapshot_carries_context_usage() {
    let (_dir, dir) = work_dir();
    let provider = Arc::new(MockProvider::new(vec![Step::Text("答复".into())]));
    let hub = build_hub(provider.clone());
    let id = new_session(&hub, &dir);
    let mut events = session_events(&hub, &id);
    hub.start_chat_stream(&id, "hi".into(), None, None, Vec::new())
        .await
        .unwrap();
    let (_, _, error) = drain_until_settled(&mut events, 15).await;
    assert!(error.is_none(), "不应有错误: {error:?}");

    let snap = hub
        .agent_snapshot(&id, "main", None, 10)
        .await
        .expect("会话快照应可读取");
    assert!(
        snap.usage.used > 0,
        "会话快照应携带上下文占用（0 会让重订阅把 ctx% 冲成 0）: {:?}",
        snap.usage
    );
    assert!(snap.usage.max > 0, "快照应携带上下文预算");
}

/// 同一 request_id 投递两次只处理一次：只起一轮、上下文里只有一份。
///
/// 回归：幂等判定曾在 session 侧、入队却在 deliver 的锁里，两次检查不在同一个
/// 临界区——并发重试两边都能通过预检查，同一条用户消息入队两遍（上下文两份，
/// 收尾后还能再起一轮）。
#[tokio::test(flavor = "multi_thread")]
async fn duplicate_request_id_is_delivered_once() {
    use wem_agent::agent::ledger::MessageKind;

    let (_dir, dir) = work_dir();
    let provider = Arc::new(MockProvider::new(vec![Step::Text("答复".into())]));
    let hub = build_hub(provider.clone());
    let id = new_session(&hub, &dir);
    let mut events = session_events(&hub, &id);

    // 并发重试：两条同 request_id 的投递同时进来
    let (first, second) = tokio::join!(
        hub.start_chat_stream(
            &id,
            "只处理一次".into(),
            Some("req-1".into()),
            None,
            Vec::new()
        ),
        hub.start_chat_stream(
            &id,
            "只处理一次".into(),
            Some("req-1".into()),
            None,
            Vec::new()
        ),
    );
    // 两条都可能拿到「已在处理」的幂等回执；也可能其中一条落在那一轮跑完之后
    //（报重复）。两者都不许是别的错误，更不许都去起轮
    for result in [&first, &second] {
        match result {
            Ok(()) => {}
            Err(wem_agent::agent::sessions::StartChatError::DuplicateRequestId) => {}
            Err(other) => panic!("同一 request_id 的投递只应幂等放行或报重复: {other:?}"),
        }
    }

    let (_, _, error) = drain_until_settled(&mut events, 15).await;
    assert!(error.is_none(), "不应有错误: {error:?}");
    assert_eq!(provider.call_count(), 1, "同一 request_id 只起一轮");

    let page = hub
        .agent_history(&id, "main", None, 100)
        .await
        .expect("历史分页");
    let delivered = page
        .entries
        .iter()
        .filter(|entry| match entry {
            wem_agent::repo::session_repo::HistoryEntry::Message { message, .. } => {
                message.kind() == MessageKind::User && message.text_content() == Some("只处理一次")
            }
            _ => false,
        })
        .count();
    assert_eq!(delivered, 1, "同一 request_id 只落盘一次");

    // 一轮跑完之后再重试：已处理完 → 拒绝重复
    let retry = hub
        .start_chat_stream(
            &id,
            "只处理一次".into(),
            Some("req-1".into()),
            None,
            Vec::new(),
        )
        .await;
    assert!(
        matches!(
            retry,
            Err(wem_agent::agent::sessions::StartChatError::DuplicateRequestId)
        ),
        "已处理完的 request_id 重试应报重复: {retry:?}"
    );
}

/// 子 agent 在等后台任务时可以结束本轮并回 Idle。
///
/// 回归：loop 终止判定曾要求子 agent 必须 send_to_main 才能结束——
/// 它在等长构建（还没有结论可报）时被强制继续跑，只能轮询 task_output
/// 或反复设 timer 空转。守卫应放行「本 agent 还有在跑的后台任务」这一情况，
/// 完成通知随后会把它唤醒继续。
#[tokio::test(flavor = "multi_thread")]
async fn sub_agent_may_end_run_while_waiting_on_background_task() {
    let command = if cfg!(windows) {
        // 纯 Start-Sleep 会被工具层的「纯等待检查」拒掉（那是反面用法），
        // 用循环表达「真在跑的长任务」
        "1..5 | ForEach-Object { Start-Sleep -Seconds 1 }"
    } else {
        "for i in $(seq 1 5); do sleep 1; done"
    };
    let provider = Arc::new(MockProvider::new(vec![
        Step::ToolCall {
            name: "shell_exec".into(),
            args: serde_json::json!({
                "command": command,
                "description": "长时间构建",
                "run_in_background": true
            }),
        },
        Step::Text("后台任务已启动，等它跑完".into()),
    ]));
    let hub = build_hub(provider.clone());
    let (_dir, dir) = work_dir();
    let id = new_session(&hub, &dir);
    let session = hub.get_session(&id).expect("session");
    let sub_id = session
        .spawn_sub_agent("跑一次构建并汇报", None, Some("builder".into()))
        .await
        .expect("spawn sub agent");

    // 先等它真正跑完脚本里的两步：spawn 之后、run 起步之前也是 idle，
    // 只看 idle 会立刻成立（第一版就是这么假绿的）
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let (status, ran) = loop {
        let roster = session.roster().await;
        let entry = roster
            .sub_agents
            .iter()
            .find(|e| e.id == sub_id)
            .expect("子 agent 应留在成员表");
        let ran = provider.call_count() >= 2;
        if (ran && entry.status == "idle") || tokio::time::Instant::now() >= deadline {
            break (entry.status.clone(), ran);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert!(
        ran,
        "子 agent 应跑完脚本里的两步（实际 provider 调用 {} 次，状态 {status}）",
        provider.call_count()
    );
    assert_eq!(
        status, "idle",
        "在等后台任务时应允许结束本轮回 Idle（实际 {status}）"
    );
    assert_eq!(
        provider.call_count(),
        2,
        "不应被 send_to_main 守卫逼出额外的继续轮"
    );

    // 收尾：销毁会话才能真正取消子 agent 的后台命令（abort 只取消主 agent 当前轮，碰不到它）
    assert!(hub.destroy_session(&id).await, "会话应可销毁");
}
