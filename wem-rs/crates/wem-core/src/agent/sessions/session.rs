//! Session — 会话（运行期对象）：一个会话在内存里的自足代表
//!
//! 房间模型：会话是一个房间，名下成员——一个主 agent（id 恒为 "main"）+
//! 若干子 agent——平铺在成员登记表里。组织归房间：查全景、找审批挂起者、
//! 空闲扫描、销毁取消，全部直接读写成员表，不经过主 agent。
//! AgentRuntime 是纯执行实体（见 runtime/agent.rs），不管组织。
//!
//! 本文件是 Session 概念的全部：定义 + AgentEntry（成员表的行）+ 按分栏
//! 组织的全部方法（基础 / 执行 / 查询设置 / 子 agent 池）。
//! 对外接口的数据形状（错误类型等）在 types.rs；数据侧在 session_events /
//! sessions 表（唯一真相），集合与生命周期在 manager.rs。

use std::sync::Arc;

use dashmap::DashMap;
use tokio::sync::{broadcast, Mutex};

use wem_protocol::context::ViewedMessage;
use wem_protocol::event::{AgentEvent, AgentState};
use wem_protocol::message::{Message, Role};
use wem_protocol::permission::{ApprovalDecision, PermissionRule};
use wem_protocol::session::{AgentConfig, AgentKind, MessageSource, UserContext};

use crate::agent::runtime::loop_runner::PersistFn;
use crate::agent::runtime::{AgentRuntime, DoneCallback};

use super::events::{SessionEvent, MAIN_ACTOR, USER_ACTOR};
use super::exec_context::ExecContext;
use super::types::{ResolvePermissionError, ResolveQuestionError, StartChatError, UpdateContextError};
use super::{RosterEntry, SessionRoster};

/// 派发类工具名——子 agent 的默认工具集里排除（树状不生图）
use crate::agent::tools::tool_surface::{ToolRole, effective_tools};

/// 成员登记表的一行。子 agent 池语义：持久执行体，待机 / 运行 / 休眠三态。
/// 真休眠 = runtime 对象销毁（None），状态只留在 session_events 消息流；
/// 唤醒时从流重放重新实例化
pub(crate) struct AgentEntry {
    /// 休眠时为 None（runtime 已销毁，唤醒时从流重放重建）；
    /// 主 agent 恒为 Some（主 agent 不休眠）
    pub runtime: Option<Arc<Mutex<AgentRuntime>>>,
    /// 主 agent 派发时给的展示名字（可用于寻址；空 = 无名，主 agent 恒空）
    pub name: String,
    /// 任务摘要（list_agents / roster 展示）
    pub summary: String,
    /// 收尾守卫标记：执行正常跑完时仍是 Running，等收尾闭包处理；
    /// 被取消 / 中止时提前改掉，收尾闭包见非 Running 跳过。
    ///（与 runtime.state 是两个东西——那是执行状态机，这是外部干预标记）
    pub status: AgentState,
    /// 最近活跃时刻（空闲超时休眠判断用）
    pub last_active: std::time::Instant,
}

/// 成员快照行：从成员表 clone 出来（id / 摘要 / runtime 句柄），
/// 读锁随收集结束释放——后续 await 不再占成员表的锁
struct MemberSnapshot {
    id: String,
    name: String,
    summary: String,
    runtime: Option<Arc<Mutex<AgentRuntime>>>,
}

pub struct Session {
    /// 连续唤醒预算（02 阶段七）：空闲会话被任务完成通知唤醒的连续次数
    /// 上限，防「唤醒→起任务→完成→再唤醒」的自激循环。用户输入时重置
    wake_budget: std::sync::atomic::AtomicUsize,
    /// 会话 id（与 SessionManager 的 map key 同值）
    pub id: String,
    /// 工作空间归属（None = 全局助手会话，不进项目列表）
    pub workspace: Option<String>,
    /// 会话级生命周期令牌：destroy 时取消，本会话全部 agent（含子 agent）
    /// 的后台维护任务挂它。住这里而非 AgentRuntime——每个 agent 若各自
    /// new 一个，destroy 只取消了主 agent 的，子 agent 的取消不到
    pub session_cancel: tokio_util::sync::CancellationToken,
    /// 成员登记表：本会话全部 agent 平铺（key = agent id；主 agent 恒为
    /// "main"，构造时插入、永不删除——表非空不变量由此保证）。
    /// Arc：外部（watchers / control）持句柄并发读写，与 Session 同寿命
    pub(crate) agents: Arc<DashMap<String, AgentEntry>>,
    /// 事件广播：直接访问，无需锁（subscribe 不该阻塞）
    event_tx: broadcast::Sender<AgentEvent>,
    /// 执行上下文：装配时注入的外部资源，之后不再回调 SessionManager
    pub(crate) exec: ExecContext,
}

/// 连续唤醒预算默认值（用户输入时重置——用户重新参与就是新一轮对话）
const WAKE_BUDGET_DEFAULT: usize = 3;

impl Session {
    // ─── 构造与基础 ──────────────────────────────────────────

    /// 装配（SessionManager 的 create/load 调用；字段一次到位，
    /// 主 agent 随构造入表——Session 建好即含完整成员）
    pub(crate) fn new(
        id: String,
        workspace: Option<String>,
        session_cancel: tokio_util::sync::CancellationToken,
        main_runtime: Arc<Mutex<AgentRuntime>>,
        event_tx: broadcast::Sender<AgentEvent>,
        exec: ExecContext,
    ) -> Self {
        let agents = Arc::new(DashMap::new());
        agents.insert(MAIN_ACTOR.to_string(), AgentEntry {
            runtime: Some(main_runtime),
            name: String::new(),
            summary: String::new(),
            status: AgentState::Idle,
            last_active: std::time::Instant::now(),
        });
        Self {
            id, workspace, session_cancel, agents, event_tx, exec,
            wake_budget: std::sync::atomic::AtomicUsize::new(WAKE_BUDGET_DEFAULT),
        }
    }

    /// 主 agent 运行时句柄（调用方自己 lock）。主 agent 恒在表里（构造
    /// 插入、无删除路径），expect 只在内存被破坏时触发
    pub fn runtime(&self) -> Arc<Mutex<AgentRuntime>> {
        self.agents.get(MAIN_ACTOR)
            .and_then(|e| e.runtime.clone())
            .expect("主 agent 恒在成员表")
    }

    /// 本会话的事件流（完整交互历史的唯一真相）
    pub(crate) fn history(&self) -> super::history::History {
        self.exec.history(&self.id)
    }

    /// 成员登记表句柄（watchers / control 持有并发读写用）
    pub(crate) fn agents_map(&self) -> Arc<DashMap<String, AgentEntry>> {
        self.agents.clone()
    }

    /// 子 agent 数量（池上限判断用）。表里除主 agent 外全是子 agent
    pub(crate) fn sub_count(&self) -> usize {
        self.agents.len() - 1
    }

    /// 子成员快照（锁外读取的第一步）：主 agent 之外全部成员的
    /// id / 摘要 / runtime 句柄——收集完读锁即释放
    fn sub_snapshots(&self) -> Vec<MemberSnapshot> {
        self.agents.iter()
            .filter(|e| e.key() != MAIN_ACTOR)
            .map(|e| MemberSnapshot {
                id: e.key().clone(),
                name: e.value().name.clone(),
                summary: e.value().summary.clone(),
                runtime: e.value().runtime.clone(),
            })
            .collect()
    }

    /// 把「id 或名字」解析成成员表里的规范 id（寻址点统一入口：
    /// send_to_agent 主→子、release_agent、cancel_agent）。id 命中优先；
    /// 否则按名字唯一匹配；都没有返回 None。主 agent 无名，只能按 "main" 命中
    fn resolve_agent(&self, needle: &str) -> Option<String> {
        if self.agents.contains_key(needle) {
            return Some(needle.to_string());
        }
        if needle.is_empty() {
            return None;
        }
        self.agents
            .iter()
            .find(|e| !e.value().name.is_empty() && e.value().name == needle)
            .map(|e| e.key().clone())
    }

    /// 成员的展示标签：有名用「名字」，无名回退 id。通知文案用
    fn agent_label(&self, agent_id: &str) -> String {
        match self.agents.get(agent_id).map(|e| e.value().name.clone()) {
            Some(n) if !n.is_empty() => format!("「{n}」"),
            _ => agent_id.to_string(),
        }
    }

    /// 事件通道（订阅本会话主 agent 的实时事件）
    pub fn event_sender(&self) -> broadcast::Sender<AgentEvent> {
        self.event_tx.clone()
    }

    /// 从配置派生工作空间归属：全局助手不归项目（None），
    /// 其余取规范化后的 working_dir（空串视为无归属）
    pub(crate) fn derive_workspace(config: &AgentConfig) -> Option<String> {
        if config.is_global {
            return None;
        }
        let ws = config.working_dir.to_string_lossy().into_owned();
        if ws.is_empty() { None } else { Some(ws) }
    }

    /// 会话全景：成员表（子 agent）+ 统一任务表（后台命令/持久进程）
    pub async fn roster(&self) -> SessionRoster {
        // 快照后锁外读状态：成员表的读锁不跨 await（跨了会堵住同分片的
        // 写操作——spawn / complete / cancel 全排队）
        let main_runtime = self.runtime();
        let snapshot = self.sub_snapshots();
        let main_status = {
            let rt = main_runtime.lock().await;
            format!("{:?}", rt.state).to_lowercase()
        };
        let mut sub_agents = Vec::new();
        for m in snapshot {
            // 休眠成员（runtime 已销毁）状态由 None 直接表达，不占锁
            let status = match &m.runtime {
                None => "hibernated".to_string(),
                Some(rt) => {
                    let s = format!("{:?}", rt.lock().await.state);
                    s.to_lowercase()
                }
            };
            sub_agents.push(RosterEntry { id: m.id, name: m.name, summary: m.summary, status });
        }
        SessionRoster {
            main_agent: RosterEntry {
                id: MAIN_ACTOR.to_string(),
                name: String::new(),
                summary: main_status.clone(),
                status: main_status,
            },
            sub_agents,
            tasks: self.exec.tools.task_registry()
                .list(&self.id)
                .into_iter()
                .filter(|r| r.kind != crate::agent::tasks::TaskKind::SubAgent)
                .map(|r| RosterEntry {
                    status: r.status.label(),
                    id: r.id.clone(),
                    name: String::new(),
                    summary: format!("[{}] {}", r.kind.label(), r.summary),
                })
                .collect(),
        }
    }

    // ─── 执行（起一轮 / 打断 / 审批 / 压缩 / 后台回流）────────

    /// 启动一轮对话。事件不随返回值交给调用方——所有会话的 AgentEvent 经
    /// 全局汇聚通道广播（subscribe_all_events），daemon 每连接一个转发任务
    /// 推给客户端，与发起连接解耦。
    /// 门检在锁内原子完成：忙拒绝 / 幂等重试放行 / 空闲置 Running + 换令牌
    /// 起一轮对话。空闲 → 直接开工；忙（Running/WaitingApproval）→ 按
    /// delivery 入队等待消费（02 末节：SessionBusy 只留给会话已销毁场景）。
    /// delivery 缺省 followUp（干完手头的再接）；steer = 下一个 step 生效
    pub async fn start_chat(
        &self,
        user_msg: String,
        request_id: Option<String>,
        delivery: Option<wem_protocol::session::DeliveryMode>,
        attachments: Vec<String>,
    ) -> Result<(), StartChatError> {
        use wem_protocol::session::DeliveryMode;
        let runtime = self.runtime();
        // 先构造完整消息（文本 + 物化附件；含文件 IO，锁外做一次，
        // 忙时入队与闲时直发共用）。文本空且无有效附件 = 无事发生
        let Some(message) = self.build_user_message(user_msg, &attachments) else {
            return Ok(());
        };
        let normalized_request_id = normalize_request_id(request_id);
        let mut idempotent_retry = false;
        // 忙时入队的结果：(队列条目 id, 排队位次, 模式)
        let mut queued: Option<(String, usize, DeliveryMode)> = None;
        {
            let mut rt = runtime.lock().await;
            if let Some(req_id) = normalized_request_id.as_deref()
                && rt.is_request_processed(req_id)
            {
                return Err(StartChatError::DuplicateRequestId);
            }
            if matches!(rt.state, AgentState::Running | AgentState::WaitingApproval) {
                if normalized_request_id.is_some()
                    && normalized_request_id.as_deref() == rt.active_request_id()
                {
                    // request_id 相同的重试：幂等放行（事件经全局通道广播）
                    idempotent_retry = true;
                } else {
                    let mode = delivery.unwrap_or_default();
                    let id = uuid::Uuid::new_v4().simple().to_string();
                    let position = rt.enqueue_input(mode, id.clone(), message.clone());
                    queued = Some((id, position, mode));
                }
            } else {
                rt.set_state(AgentState::Running);
                rt.run_generation += 1;
                rt.begin_request(normalized_request_id.clone());
                // 新一轮：换全新的取消令牌（CancellationToken 一次取消即永久，
                // 不换则上一轮 abort 的旧令牌会让本轮执行一起步就退出）
                rt.cancel = tokio_util::sync::CancellationToken::new();
                // abort 保留的 followUp 残留迁到 steer 队列头部（保持原序）：
                // run 入口先排空——「排着的活等下次显式 send 时按序消费」
                let mut leftovers = rt.claim_next_loop();
                while let Some(input) = leftovers.pop() {
                    rt.next_step_queue.push_front(input);
                }
            }
        }

        if idempotent_retry {
            return Ok(()); // 事件经全局通道广播，重试方订阅即可收到
        }

        // 入队路径：落 InputQueued 事件 + 广播排队提示（排空不单独广播——
        // 消息会以正常 user 消息出现在流里）
        if let Some((id, position, mode)) = queued {
            // 队列可见性：先取文本（message 随后被 persist 消费），广播入队
            // 事件——客户端据此维护排队列表，支持 Alt+↑ 回退编辑
            let queued_text = message.text_content().unwrap_or_default().to_string();
            let persist: PersistFn = self.exec.main_persist_fn(self.id.clone());
            persist(USER_ACTOR, SessionEvent::InputQueued {
                id: id.clone(),
                delivery: mode,
                message,
            });
            let hint = match mode {
                DeliveryMode::Steer => "下一轮执行前生效",
                DeliveryMode::FollowUp => "本任务结束后接续",
            };
            let _ = self.event_tx.send(AgentEvent::InputQueued { id, text: queued_text });
            let _ = self.event_tx.send(AgentEvent::SystemNotice {
                text: format!("已排队：第 {position} 位（{hint}）"),
            });
            return Ok(());
        }

        // 用户输入 = 重新参与：唤醒预算重置（新一轮对话开始）
        self.wake_budget
            .store(WAKE_BUDGET_DEFAULT, std::sync::atomic::Ordering::Release);

        // 主 agent 的执行：无完成回调（run 结束即回 Idle）
        AgentRuntime::run(runtime, self.id.clone(), Some(message), None).await;
        Ok(())
    }

    /// 撤回一条排队输入（回退编辑）：从 runtime 队列摘除、落销账事件
    ///（InputClaimed，重放/崩溃恢复不再重投），返回文本供客户端放回输入框。
    /// 只回文本——排队中的图片附件不随撤回返还（边缘场景，注释在此说明）
    pub async fn dequeue_input(&self, id: &str) -> Result<String, String> {
        let input = self
            .runtime()
            .lock()
            .await
            .dequeue(id)
            .ok_or_else(|| "排队条目不存在（可能已被消费）".to_string())?;
        let text = input.message.text_content().unwrap_or_default().to_string();
        let persist: PersistFn = self.exec.main_persist_fn(self.id.clone());
        persist(USER_ACTOR, SessionEvent::InputClaimed { ids: vec![id.to_string()] });
        let _ = self.event_tx.send(AgentEvent::InputClaimed { id: id.to_string() });
        Ok(text)
    }

    /// 构造用户消息：文本 + 附件（物化进会话数据目录）。附件全无效时退化为
    /// 纯文本消息；文本空且无有效附件时返回 None（调用方跳过，无事发生）
    fn build_user_message(&self, user_msg: String, attachments: &[String]) -> Option<Message> {
        if attachments.is_empty() {
            return (!user_msg.trim().is_empty()).then_some(Message::user(user_msg));
        }
        let paths = self.materialize_uploads(attachments);
        let mut content: Vec<wem_protocol::message::ContentBlock> = Vec::new();
        if !user_msg.trim().is_empty() {
            content.push(wem_protocol::message::ContentBlock::Text { text: user_msg });
        }
        for p in paths {
            content.push(wem_protocol::message::ContentBlock::Image { path: p });
        }
        (!content.is_empty()).then_some(Message {
            role: Role::User,
            content,
        })
    }

    /// 附件物化：复制进会话数据目录（原路径可能被移动/删除，历史里的图要
    /// 长期可引用）。仅接受图片扩展名；失败的跳过
    fn materialize_uploads(&self, attachments: &[String]) -> Vec<String> {
        let dir = wem_protocol::paths::data_root()
            .join("sessions")
            .join(&self.id)
            .join("uploads");
        let mut out = Vec::new();
        for a in attachments {
            let src = std::path::Path::new(a);
            let Some(ext) = src
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
            else {
                continue;
            };
            if wem_protocol::message::ContentBlock::image_media_type(&src.to_string_lossy())
                .is_none()
            {
                continue;
            }
            if std::fs::create_dir_all(&dir).is_err() {
                continue;
            }
            let dst = dir.join(format!("{}.{}", uuid::Uuid::new_v4().simple(), ext));
            if std::fs::copy(src, &dst).is_ok() {
                out.push(dst.to_string_lossy().into_owned());
            }
        }
        out
    }

    /// 中止当前正在进行的轮次：取消的是 runtime 里「这一轮」的令牌，不是
    /// 会话本身——下一轮 start 会换新令牌，会话可继续用
    pub async fn abort(&self) {
        let runtime = self.runtime();
        let mut rt = runtime.lock().await;
        rt.cancel.cancel();
        // 02 末节 abort 语义：清 steer（过时的即时纠正没有意义），
        // followUp 保留（下次显式 send 时按序消费，不自动续跑）
        rt.clear_next_step();
    }

    /// 会话内历史检索（/search；History::search 的实现接线到此）。
    /// 返回命中的消息文本（按流序，最多 limit 条）
    pub fn search_history(&self, query: &str, limit: usize) -> Vec<String> {
        self.exec
            .history(&self.id)
            .search(query, limit)
            .into_iter()
            .filter_map(|m| m.text_content().map(|t| t.to_string()))
            .collect()
    }

    /// 列出本会话的编辑快照点（/rewind 的列表数据源；按时间倒序）
    pub fn list_snapshots(&self) -> Vec<(String, crate::agent::sessions::SnapshotManifest)> {
        crate::agent::sessions::SnapshotStore::new(&self.id).list_points()
    }

    /// 终止长任务（/agents 面板的终止键；与模型侧 task_terminate 同一停止入口——
    /// 登记行自带 stop，工具域与 UI 不按种类分派）
    pub async fn terminate_task(&self, task_id: &str) -> Result<bool, String> {
        let row = self
            .exec
            .tools
            .task_registry()
            .find(&self.id, task_id)
            .ok_or_else(|| format!("任务不存在：{task_id}"))?;
        if row.status.is_terminal() {
            return Ok(false); // 已结束：幂等空操作
        }
        match &row.stop {
            Some(stop) => Ok(stop.stop().await),
            None => Err("该任务没有停止入口".to_string()),
        }
    }

    /// 列工作目录（或其中某子目录）的一层内容（session.list_files RPC；
    /// webview 的 @ 文件候选数据源）。只允许工作目录内；隐藏文件跳过
    ///（对齐桌面端 fs:readdir 的行为）；一层最多 200 条
    pub async fn list_files(&self, subdir: Option<&str>) -> Result<Vec<super::types::DirEntryInfo>, String> {
        let runtime = self.runtime();
        let wd = {
            let rt = runtime.lock().await;
            rt.config.working_dir.clone()
        };
        let base = match subdir {
            Some(s) if !s.is_empty() => {
                // 相对 = 工作目录下；绝对 = 原样（仍须在工作目录内——
                // webview 的 readdir 调用面传绝对路径）
                let p = std::path::Path::new(s);
                let joined = if p.is_absolute() { p.to_path_buf() } else { wd.join(p) };
                // 越界检查（.. 组件与包含性）——与编辑守卫同一纪律
                if joined
                    .components()
                    .any(|c| c == std::path::Component::ParentDir)
                    || !joined.starts_with(&wd)
                {
                    return Err("路径在工作目录之外".to_string());
                }
                joined
            }
            _ => wd,
        };
        let entries = std::fs::read_dir(&base).map_err(|e| format!("读取目录失败：{e}"))?;
        let mut out = Vec::new();
        for entry in entries.flatten() {
            // 隐藏文件跳过（与桌面端 main 的 fs:readdir 一致）
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let Ok(ft) = entry.file_type() else { continue };
            out.push(super::types::DirEntryInfo {
                name: entry.file_name().to_string_lossy().into_owned(),
                path: entry.path().to_string_lossy().into_owned(),
                is_directory: ft.is_dir(),
                is_file: ft.is_file(),
            });
            if out.len() >= 200 {
                break;
            }
        }
        // 目录在前，同组按名排序（与桌面端一致——候选列表可预期）
        out.sort_by(|a, b| {
            b.is_directory
                .cmp(&a.is_directory)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(out)
    }

    /// 读长任务输出（观察视图的查看入口；与模型侧 task_output 同一读入口）。
    /// offset = None 从头读（首拉）；Some(n) 从第 n 字符起（增量）。
    /// 输出源各按自身语义：文件按偏移跳过、持久进程忽略偏移给新产出、
    /// 存档给当前尾部
    pub async fn read_task_output(
        &self,
        task_id: &str,
        offset: Option<usize>,
    ) -> Result<String, String> {
        let row = self
            .exec
            .tools
            .task_registry()
            .find(&self.id, task_id)
            .ok_or_else(|| format!("任务不存在：{task_id}"))?;
        match &row.output {
            Some(src) => Ok(src.read(offset).await),
            None => Err("该任务没有可读输出".to_string()),
        }
    }

    /// 撤销到快照点（/rewind，08-edit-trust 设计二）：先把点内记录的文件的
    /// 当前状态另存为「撤销前」点（本次恢复自身可再撤销），再把原文写回。
    /// 返回恢复的文件数
    pub async fn rewind_to_snapshot(&self, point: &str) -> Result<usize, String> {
        let store = crate::agent::sessions::SnapshotStore::new(&self.id);
        let manifest = store
            .list_points()
            .into_iter()
            .find(|(id, _)| id == point)
            .map(|(_, m)| m)
            .ok_or_else(|| format!("快照点不存在：{point}"))?;
        // 撤销前点：把待恢复文件们的当前版本留一份
        if let Some(undo) = store.open_point() {
            for entry in &manifest.files {
                store.save_file(&undo, std::path::Path::new(&entry.path));
            }
        }
        let restored = store.restore(point)?;
        // 撤销是重要状态变化：告知模型（它对自己改动被撤销应有感知，
        // 否则会基于错误认知继续干活）与 UI
        let _ = self.event_tx.send(AgentEvent::SystemNotice {
            text: format!("已撤销到快照点 {point}（恢复 {restored} 个文件；本次撤销可再撤销）"),
        });
        Ok(restored)
    }

    /// 审批决定路由：挂起者可能是主 agent，也可能是任一子 agent
    ///（Ask 决定写进各自 runtime 的 pending_approval）。先查主，没有再查子
    pub async fn resolve_permission(&self, decision: ApprovalDecision) -> Result<(), ResolvePermissionError> {
        let main_rt = self.runtime();
        let main_pending = main_rt.lock().await.pending_approval.take();
        let (pending, rt_arc) = match main_pending {
            Some(p) => (p, main_rt),
            // 主没有 → 遍历成员表找挂起者（休眠成员 runtime 为 None，跳过）。
            // 快照后锁外取：成员表读锁不跨 await
            None => {
                let sub_runtimes: Vec<Arc<Mutex<AgentRuntime>>> = self.agents.iter()
                    .filter(|e| e.key() != MAIN_ACTOR)
                    .filter_map(|e| e.value().runtime.clone())
                    .collect();
                let mut found = None;
                for sub_rt in sub_runtimes {
                    let p = sub_rt.lock().await.pending_approval.take();
                    if let Some(p) = p {
                        found = Some((p, sub_rt));
                        break;
                    }
                }
                found.ok_or(ResolvePermissionError::NoPendingApproval)?
            }
        };
        {
            let mut rt = rt_arc.lock().await;
            if rt.state == AgentState::WaitingApproval {
                rt.set_state(AgentState::Running);
            }
        }
        pending.tx.send(decision)
            .map_err(|_| ResolvePermissionError::ApprovalChannelClosed)
    }

    /// 回答提问（ask_user 的回执入口，RPC session.resolve_question 调用）：
    /// answers = 每问的答案（按 id 映射）；None = 用户放弃（按未回答处理——
    /// 挂起通道直接关闭，等待端得「未回答」）。工具只给主 agent，挂起槽
    /// 只在主 runtime——不必像审批那样遍历成员表
    pub async fn resolve_question(
        &self,
        answers: Option<Vec<wem_protocol::event::QuestionAnswer>>,
    ) -> Result<(), ResolveQuestionError> {
        let main_rt = self.runtime();
        let pending = {
            let mut rt = main_rt.lock().await;
            let p = rt
                .pending_question
                .take()
                .ok_or(ResolveQuestionError::NoPendingQuestion)?;
            if rt.state == AgentState::WaitingApproval {
                rt.set_state(AgentState::Running);
            }
            p
        };
        match answers {
            Some(a) => pending
                .tx
                .send(a)
                .map_err(|_| ResolveQuestionError::QuestionChannelClosed),
            // 放弃：drop 发送端 → 等待端 recv 失败 → 「未回答」。不是错误
            None => Ok(()),
        }
    }

    /// 手动触发压缩（/compact 命令用）。走与自动压缩同一条 compact 管线。
    /// 与执行互斥：自动压缩在执行间隙执行，手动压缩必须避开进行中的
    /// 执行——检查与占位在同一把 runtime 锁内完成（start_chat 的检查+置
    /// Running 也在锁内），压缩期间新执行被 SessionBusy 拒绝
    pub async fn force_compact(&self) -> Result<(), String> {
        let runtime = self.runtime();
        let cm = {
            let mut rt = runtime.lock().await;
            if matches!(rt.state, AgentState::Running | AgentState::WaitingApproval) {
                return Err("会话进行中，完成当前回复后再压缩".to_string());
            }
            // 占位（不发事件）：压缩期间 start_chat 因 Running 拒绝新执行
            rt.set_state(AgentState::Running);
            rt.context_manager.clone()
        };

        // 路由：policy.compact_model 优先（provider 成对换；对齐后台压缩的路由），
        // 未配置或查不到回退会话当前模型
        let session_model = runtime.lock().await.config.model.clone();
        let compact_model = cm.lock().await.policy().compact_model.clone();
        let route = {
            let registry = self.exec.registry.read().expect("registry lock poisoned");
            match compact_model.filter(|m| registry.resolve(m).is_some()) {
                Some(m) => registry.resolve_route(&m),
                None => registry.resolve_route(&session_model),
            }
        };
        let persist: PersistFn = self.exec.main_persist_fn(self.id.clone());
        let result = match route {
            Ok((model, provider)) => {
                cm.lock().await.compact(
                    MAIN_ACTOR,
                    provider.as_ref(), &model, &persist,
                ).await
            }
            Err(e) => Err(e),
        };
        // 恢复空闲（成功失败都恢复——占位只为了压缩期间的互斥）
        runtime.lock().await.set_state(AgentState::Idle);
        result
    }

    /// 清空对话（/clear）：先往流里写清空边界（持久事实），再清内存上下文。
    /// 只清内存会让「界面空了、恢复后又全回来」；只写事件不清内存则这一轮请求
    /// 还带着旧历史——曾经就是这样：清空后第一条消息仍撞同一个 400
    pub async fn clear_conversation(&self) {
        self.history()
            .append("system", &SessionEvent::Cleared { agent_id: None });
        let runtime = self.runtime();
        runtime
            .lock()
            .await
            .context_manager
            .lock()
            .await
            .clear_conversation();
    }

    /// 注入消息到主 agent 上下文并按需启动执行——所有非用户输入的
    /// 统一入口（通知监听 / 子 agent 落定汇报）。
    /// 忙（Running/WaitingApproval）：通知入队（上下文尾部可能有未闭合的
    /// tool_use，直接 append 会破坏配对相邻性），下一个 step 边界排干。
    /// 空闲：注入 + 起新执行。scheduled = 约定型触发（定时器），不受
    /// 连续唤醒预算管；自发型（任务完成）预算只数它
    pub async fn inject_and_start(&self, text: &str, source: MessageSource, scheduled: bool) {
        let runtime = self.runtime();
        // 一个动作两步：persist 落 session 流（真相先进账本）+ 内存侧入位
        let msg = Message::user(text.to_string());
        self.history().append(
            "system",
            &SessionEvent::Message { message: msg.clone(), source: Some(source) },
        );
        {
            let mut rt = runtime.lock().await;
            let idle = !matches!(rt.state, AgentState::Running | AgentState::WaitingApproval);
            if idle {
                // 唤醒预算：空闲时自发型通知连续唤醒到次数即停，只留注入
                // 内容等下次用户输入——防自激循环（01 阶段七 dsh 的教训）；
                // 约定型（scheduled）是设定时的承诺，不进预算
                if !scheduled {
                    let budget = self.wake_budget.fetch_update(
                        std::sync::atomic::Ordering::AcqRel,
                        std::sync::atomic::Ordering::Acquire,
                        |b| (b > 0).then_some(b - 1),
                    );
                    if budget.is_err() {
                        tracing::info!("连续唤醒预算用完，通知仅入队、不再唤醒");
                        let mut cm = rt.context_manager.lock().await;
                        cm.push_pending_notice(msg);
                        return;
                    }
                }
                rt.context_manager.lock().await.append_message(msg, Some(source));
                rt.set_state(AgentState::Running);
                rt.run_generation += 1;
                rt.cancel = tokio_util::sync::CancellationToken::new();
            } else {
                // 忙：入队等边界（不 append——见方法注释）
                rt.context_manager.lock().await.push_pending_notice(msg);
                return;
            }
        }
        // 空闲：起新执行消化注入（无触发消息）
        AgentRuntime::run(runtime, self.id.clone(), None, None).await;
    }

    // ─── 查询与设置 ──────────────────────────────────────────

    /// 用户上下文更新（归 ContextManager——环境层）
    pub async fn update_user_context(&self, ctx: UserContext) -> Result<(), UpdateContextError> {
        let runtime = self.runtime();
        runtime.lock().await.context_manager.lock().await.set_user_context(ctx);
        Ok(())
    }

    /// 消息投影（session.get RPC 用）：从主 agent 的内存上下文取，剥掉来源标记
    pub async fn messages(&self) -> Vec<Message> {
        let runtime = self.runtime();
        let cm = runtime.lock().await.context_manager.clone();
        cm.lock().await.context_messages()
    }

    /// 主 agent 当前配置快照（session.get 恢复用）：与落流里最后一条 Meta 一致，
    /// 让客户端恢复会话后知道「这个会话在用什么模型」而不是全局默认
    pub async fn config(&self) -> wem_protocol::session::AgentConfig {
        self.runtime().lock().await.config.clone()
    }

    /// 会话权限规则快照（/permissions 命令用；deny 组在前、组内按来源优先级）
    pub async fn list_permissions(&self) -> Vec<PermissionRule> {
        let runtime = self.runtime();
        let permission = runtime.lock().await.permission.clone();
        permission.lock().await.list_rules()
    }

    pub async fn set_model(&self, model: String) -> Result<(), String> {
        let runtime = self.runtime();
        self.exec.registry.read().expect("registry lock poisoned").resolve_route(&model)?;
        let new_config = {
            let mut rt = runtime.lock().await;
            rt.config.model = model;
            rt.config.clone()
        };
        // 配置变更入流：恢复取流里最后一条 Meta，运行期修改重启后不丢
        self.history().append("system", &SessionEvent::Meta {
            workspace: self.workspace.clone(),
            main_agent: new_config,
        });
        Ok(())
    }

    /// 会话级思考档位（变更入流，重启后保持）
    pub async fn set_thinking(&self, thinking: Option<String>) {
        let runtime = self.runtime();
        let new_config = {
            let mut rt = runtime.lock().await;
            rt.config.thinking = thinking;
            rt.config.clone()
        };
        self.history().append("system", &SessionEvent::Meta {
            workspace: self.workspace.clone(),
            main_agent: new_config,
        });
    }

    // ─── 子 agent 池（出生 / 生命周期 / 通信 / 休眠 / 唤醒）──

    /// 派发一个子 agent（spawn_agent 工具的内部实现）。
    /// 异步：立即返回 agent_id，子 agent 的执行在后台跑。
    /// 任务指令作为初始上下文注入（source=User——对子 agent 来说主 agent 就是任务发起者）。
    /// name：主 agent 给的可读标签（展示 + 寻址）；空 = 无名。本会话内唯一
    pub async fn spawn_sub_agent(
        self: &Arc<Self>,
        task: &str,
        tools_override: Option<Vec<String>>,
        name: Option<String>,
    ) -> Result<String, String> {
        let agent_id = format!("sub-{}", uuid::Uuid::new_v4().simple());
        // 名字：规范化后必须在本会话内唯一（寻址按名字唯一匹配的前提）
        let name = normalize_agent_name(name.as_deref());
        if self.exec.tools.task_registry().name_taken(&self.id, &name) {
            return Err(format!("名字「{name}」已被本会话另一个子 agent 占用，换一个"));
        }
        let main_runtime = self.runtime();
        let mut config = main_runtime.lock().await.config.clone();
        // 池上限：待机 + 运行 + 休眠都占名额，到顶需先释放一个（鼓励主动释放）
        let max = *self.exec.max_sub_agents.read().expect("max_sub_agents lock poisoned");
        if self.sub_count() >= max {
            return Err(format!(
                "子 agent 池已满（{}/{}）：先释放一个不再需要的子 agent 再新建",
                self.sub_count(), max
            ));
        }
        // 工具集：显式指定用指定的；缺省继承主 agent。两条路都要剔除派发类
        // ——树状不生图是不变量，不受显式指定影响
        // 工具面走统一裁剪：显式指定对齐主 agent 的可用集，缺省继承；
        // 子角色一律剔除派发工具（树状不生图是不变量）
        let base = config.allowed_tools.clone();
        config.allowed_tools = effective_tools(
            ToolRole::SubAgent,
            tools_override.filter(|t| !t.is_empty()).as_deref().unwrap_or(&base),
            &base,
        );
        // 专用 system prompt：身份段写明子 agent 职责，工具/环境段组装时自动追加
        config.system_prompt_override = Some(
            crate::agent::context::sub_agent_identity_section(MAIN_ACTOR, task),
        );

        // 初始上下文 = 任务指令
        let initial_context = vec![ViewedMessage::new(Message::user(task.to_string()), Some(MessageSource::User))];
        let runtime = Arc::new(Mutex::new(self.build_sub_runtime(
            agent_id.clone(), config.clone(), initial_context,
        ).await));

        // 子 agent 流的 Meta 事件（config 入流：唤醒时从流恢复 config，
        // 与主 agent 同一套机制）+ 任务指令（唤醒时上下文从流重放，
        // 只进内存的话休眠一轮任务就丢了）
        let sub_history = self.exec.history(&agent_id);
        sub_history.append(MAIN_ACTOR, &SessionEvent::Meta {
            workspace: self.workspace.clone(),
            main_agent: config,
        });
        sub_history.append(MAIN_ACTOR, &SessionEvent::Message {
            message: Message::user(task.to_string()),
            source: Some(MessageSource::User),
        });

        // 登记：成员表 + agents 表
        let summary = crate::util::truncate_chars(task.trim(), 80);
        if let Some(db) = self.exec.db.as_ref() {
            crate::repo::agent_repo::insert_running(
                db, &agent_id, &self.id, MAIN_ACTOR, &name, &summary, &crate::util::now_iso(),
            );
        }
        self.agents.insert(agent_id.clone(), AgentEntry {
            runtime: Some(runtime.clone()),
            name: name.clone(),
            summary,
            status: AgentState::Running,
            last_active: std::time::Instant::now(),
        });
        // 统一任务表登记（规格与唤醒补登记共用一份）
        self.exec
            .tools
            .task_registry()
            .clone()
            .spawn_with_id(&self.id, &agent_id, self.sub_task_spawn(&agent_id, task, &name));

        // 起执行：跑完回待机（无触发消息——任务已在初始上下文）
        self.start_sub_loop(&runtime, &agent_id).await;
        Ok(agent_id)
    }

    /// 构造子 agent 的 runtime（spawn 出生 / 唤醒重建共用）：
    /// 自建事件通道（转发任务带 agent_id 汇入全局）+ 子流 persist
    async fn build_sub_runtime(
        &self,
        agent_id: String,
        config: AgentConfig,
        initial_context: Vec<ViewedMessage>,
    ) -> AgentRuntime {
        let (sub_tx, _) = broadcast::channel(256);
        self.exec.forward_events(&self.id, Some(agent_id.clone()), &sub_tx);
        let deps = self.exec.runtime_deps(sub_tx, self.exec.sub_persist_fn(agent_id.clone()));
        let mut sub = AgentRuntime::new_sub(
            agent_id,
            MAIN_ACTOR.to_string(),
            config,
            &self.exec.global_policy,
            initial_context,
            self.session_cancel.clone(),
            deps,
        );
        // 权限继承：运行时规则（审批沉淀）随主 agent 走，子 agent 与主共用同一引擎
        sub.permission = self.runtime().lock().await.permission.clone();
        sub
    }

    /// 给子 agent 起一个执行（spawn 出生 / 派活 / 唤醒后复用）。
    /// 跑完统一走 complete_sub_agent 回待机
    async fn start_sub_loop(self: &Arc<Self>, runtime: &Arc<Mutex<AgentRuntime>>, agent_id: &str) {
        let on_done: DoneCallback = {
            let session = self.clone();
            let agent_id = agent_id.to_string();
            Arc::new(move || {
                let session = session.clone();
                let agent_id = agent_id.clone();
                Box::pin(async move { session.complete_sub_agent(&agent_id).await })
            })
        };
        AgentRuntime::run(runtime.clone(), self.id.clone(), None, Some(on_done)).await;
    }

    /// 子 agent 完成一轮任务：回待机（Idle），不落定。池语义下子 agent 是
    /// 持久执行体，干完等下次派活，空闲超时才休眠——这里只更新状态与摘要。
    /// 守卫：状态已非 Running（被取消 / 释放处理）就跳过，不覆盖
    pub async fn complete_sub_agent(self: &Arc<Self>, agent_id: &str) {
        {
            let Some(entry) = self.agents.get(agent_id) else { return };
            if entry.value().status != AgentState::Running {
                return; // 已被取消 / 释放处理，不覆盖
            }
        }
        // 摘要 = 最后一条 assistant 文本的尾部（没有则提示无输出）
        let summary = {
            let Some(runtime) = self.agents.get(agent_id).and_then(|e| e.value().runtime.clone()) else { return };
            let cm = runtime.lock().await.context_manager.clone();
            let cm = cm.lock().await;
            cm.context().iter().rev()
                .find(|v| v.message.role == Role::Assistant)
                .and_then(|v| v.message.text_content().map(str::to_string))
                .map(|t| crate::util::truncate_chars(t.trim(), 400))
                .unwrap_or_else(|| "(无文本输出)".into())
        };
        if let Some(mut entry) = self.agents.get_mut(agent_id) {
            let rt = entry.value_mut().runtime.clone();
            entry.value_mut().status = AgentState::Idle;
            entry.value_mut().last_active = std::time::Instant::now();
            drop(entry);
            // 执行收尾设了 Completed，这里覆盖回 Idle（子 agent 的常态是待机）
            if let Some(rt) = rt {
                rt.lock().await.set_state(AgentState::Idle);
            }
        }
        // 持久登记更新为待机（状态列随生命周期走，不再是终态）
        if let Some(db) = self.exec.db.as_ref() {
            crate::repo::agent_repo::update_status(db, agent_id, "idle", &summary);
        }
        // 统一任务表：本轮结束进待机（Idle 不是终态——实体还在，可再派活）
        self.exec.tools.task_registry().settle(
            &self.id, agent_id, crate::agent::tasks::TaskStatus::Idle,
        );
        // 通知主 agent：干完一轮转入待机（走统一通知通道，来源保持 SubAgent
        // 分账可见；细节用 task_output 读存档）
        let notice = format!("[sub agent {} 完成，转入待机] {summary}", self.agent_label(agent_id));
        self.exec.tools.task_registry().notify(crate::agent::tasks::Notice {
            session_id: self.id.clone(),
            text: notice,
            scheduled: false,
            source: MessageSource::SubAgent,
        });
    }

    /// 子 agent 接新活：登记行回到 Running、说明换成新任务
    /// （Idle → Running 的状态迁移，输出源不变）
    /// 再派活：登记行回 Running 并换说明。registry 是内存表（daemon 重启
    /// 即失）——行缺失（重启后唤醒重建的活体）则**补登记**：活着的执行体
    /// 绝不在册外（否则 task_list/task_output 全看不见它）
    async fn rearm_sub_task(self: &Arc<Self>, agent_id: &str, task: &str) {
        let registry = self.exec.tools.task_registry();
        if registry.rearm(&self.id, agent_id, crate::util::truncate_chars(task.trim(), 80)) {
            return;
        }
        // 行缺失（重启后唤醒重建的活体）：补登记——名字从成员表取，不丢标签
        let name = self.agents.get(agent_id).map(|e| e.value().name.clone()).unwrap_or_default();
        registry
            .clone()
            .spawn_with_id(&self.id, agent_id, self.sub_task_spawn(agent_id, task, &name));
    }

    /// 子 agent 的登记规格（出生与唤醒补登记共用——一个实体一处定义）：
    /// id = agent_id；name = 展示标签；输出源 = 存档尾部；停止入口 = 打断当前轮保留实体
    pub(crate) fn sub_task_spawn(self: &Arc<Self>, agent_id: &str, task: &str, name: &str) -> crate::agent::tasks::TaskSpawn {
        let history = self.exec.history(agent_id);
        crate::agent::tasks::TaskSpawn {
            kind: crate::agent::tasks::TaskKind::SubAgent,
            name: name.to_string(),
            summary: crate::util::truncate_chars(task.trim(), 80),
            stop: Some(std::sync::Arc::new(
                crate::agent::tasks::output_sources::SubAgentStop::new(self, agent_id.to_string()),
            )),
            output: Some(std::sync::Arc::new(move |_task_id: &str| {
                std::sync::Arc::new(
                    crate::agent::tasks::output_sources::AgentLogSource::new(history.clone()),
                )
            })),
        }
    }

    /// 中止子 agent 当前任务（cancel_agent 的内部实现）：取消执行，回待机。
    /// 不释放——子 agent 保留，可再次派活。提前标 Idle，执行退出闭包调
    /// complete 时守卫跳过，不覆盖这里的待机标记。agent_id 可传 id 或名字
    pub async fn cancel_sub_agent(&self, agent_id: &str) -> Result<(), String> {
        let agent_id = self
            .resolve_agent(agent_id)
            .ok_or_else(|| format!("子 agent {agent_id} 不存在（传 id 或名字）"))?;
        let Some(entry) = self.agents.get(&agent_id) else {
            return Err(format!("子 agent {agent_id} 不存在"));
        };
        if entry.value().status != AgentState::Running {
            // 幂等：已经不跑了就是目标已达成（停止语义，不是报错）
            return Ok(());
        }
        let runtime = entry.value().runtime.clone();
        drop(entry);
        if let Some(rt) = runtime.as_ref() {
            rt.lock().await.cancel.cancel();
        }
        if let Some(mut e) = self.agents.get_mut(&agent_id) {
            e.value_mut().status = AgentState::Idle;
            e.value_mut().last_active = std::time::Instant::now();
        }
        if let Some(db) = self.exec.db.as_ref() {
            crate::repo::agent_repo::update_status(db, &agent_id, "idle", "被主 agent 中止");
        }
        // 中断保留：回待机（Idle 不是终态——实体还在池里，可再派活）
        self.exec.tools.task_registry().settle(
            &self.id, &agent_id, crate::agent::tasks::TaskStatus::Idle,
        );
        Ok(())
    }

    /// 释放子 agent（release_agent 工具）：完全删除——移出成员表、删登记、
    /// 删自己的执行流（session_events 里键 = agent_id 的行）。腾出池名额。
    /// agent_id 可传 id 或名字
    pub async fn release_sub_agent(&self, agent_id: &str) -> Result<(), String> {
        let agent_id = self
            .resolve_agent(agent_id)
            .ok_or_else(|| format!("子 agent {agent_id} 不存在（传 id 或名字）"))?;
        let Some(entry) = self.agents.get(&agent_id) else {
            return Err(format!("子 agent {agent_id} 不存在"));
        };
        // 运行中的先取消执行，再移除（执行退出闭包 complete 会发现条目已删，安全返回）
        if entry.value().status == AgentState::Running
            && let Some(rt) = entry.value().runtime.as_ref() {
                rt.lock().await.cancel.cancel();
            }
        drop(entry);
        self.agents.remove(&agent_id);
        if let Some(db) = self.exec.db.as_ref() {
            crate::repo::agent_repo::delete_agent(db, &agent_id);
        }
        self.exec.tools.task_registry().settle(
            &self.id, &agent_id, crate::agent::tasks::TaskStatus::Cancelled,
        );
        // 执行流一并删（成员表没了它，留着就是无主数据）
        self.exec.history(&agent_id).delete();
        Ok(())
    }

    /// fork 当前主 agent 到后台（fork_current 工具）：克隆主 runtime 成子 agent
    /// （保留上下文与权限的运行时状态），主 agent 让出前台（cancel 当前执行回空闲）
    pub async fn fork_current(self: &Arc<Self>) -> Result<String, String> {
        let main_runtime = self.runtime();
        let agent_id = format!("sub-{}", uuid::Uuid::new_v4().simple());
        let max = *self.exec.max_sub_agents.read().expect("max_sub_agents lock poisoned");
        if self.sub_count() >= max {
            return Err(format!("子 agent 池已满（{}/{}）：先释放一个再 fork", self.sub_count(), max));
        }
        // 克隆主 runtime 状态，改身份成子 agent（id/parent/kind），
        // 并剔除派发工具——树状不生图是不变量，fork 的子 agent 也不能再派
        let mut cp = main_runtime.lock().await.checkpoint().await;
        cp.id = agent_id.clone();
        cp.parent = Some(MAIN_ACTOR.to_string());
        cp.kind = AgentKind::Sub;
        cp.config.allowed_tools =
            effective_tools(ToolRole::SubAgent, &cp.config.allowed_tools, &cp.config.allowed_tools);
        // 子 agent 的执行端与主分流：自己的事件通道 + 子流 persist
        let (sub_tx, _) = broadcast::channel(256);
        self.exec.forward_events(&self.id, Some(agent_id.clone()), &sub_tx);
        let deps = self.exec.runtime_deps(sub_tx, self.exec.sub_persist_fn(agent_id.clone()));
        let restored = AgentRuntime::from_checkpoint(cp.clone(), self.session_cancel.clone(), deps);
        let runtime = Arc::new(Mutex::new(restored));

        // fork 出生的 config 与继承的全部上下文都要入流（唤醒时从流重放，
        // 与 spawn 出生同构）：只进内存的话，休眠一轮继承的对话就全丢了
        let sub_history = self.exec.history(&agent_id);
        sub_history.append(MAIN_ACTOR, &SessionEvent::Meta {
            workspace: self.workspace.clone(),
            main_agent: cp.config,
        });
        for viewed in &cp.context {
            sub_history.append(MAIN_ACTOR, &SessionEvent::Message {
                message: viewed.message.clone(),
                source: viewed.source,
            });
        }
        // 登记 + 注册
        if let Some(db) = self.exec.db.as_ref() {
            crate::repo::agent_repo::insert_running(
                db, &agent_id, &self.id, MAIN_ACTOR, "", "fork 自主 agent", &crate::util::now_iso(),
            );
        }
        self.agents.insert(agent_id.clone(), AgentEntry {
            runtime: Some(runtime.clone()),
            name: String::new(),
            summary: "fork 自主 agent".into(),
            status: AgentState::Running,
            last_active: std::time::Instant::now(),
        });
        {
            let history = self.exec.history(&agent_id);
            self.exec.tools.task_registry().clone()
                .spawn_with_id(&self.id, &agent_id, crate::agent::tasks::TaskSpawn {
                    kind: crate::agent::tasks::TaskKind::SubAgent,
                    name: String::new(),
                    summary: "fork 自主 agent".into(),
                    stop: Some(std::sync::Arc::new(
                        crate::agent::tasks::output_sources::SubAgentStop::new(self, agent_id.clone()),
                    )),
                    output: Some({
                        let history = history.clone();
                        std::sync::Arc::new(move |_task_id: &str| {
                            std::sync::Arc::new(crate::agent::tasks::output_sources::AgentLogSource::new(history.clone()))
                        })
                    }),
                });
        }
        // 起子执行
        self.start_sub_loop(&runtime, &agent_id).await;
        // 主 agent 让出：cancel 当前执行，收尾回空闲接新输入
        main_runtime.lock().await.cancel.cancel();
        Ok(agent_id)
    }

    /// 空闲休眠扫描（单个会话）：Idle 且超过 timeout → 真休眠（销毁 runtime，
    /// 释放内存）。状态在 session_events 流（键 = agent_id），唤醒时
    /// 从流重放。由 watchers 的定时循环调用
    pub async fn hibernate_idle_sub_agents(&self, timeout: std::time::Duration) {
        // 两段式：先在迭代里筛出候选（迭代持有的读锁未释放时对同一分片
        // 加写锁会自己锁死自己），锁外再逐个改写
        let candidates: Vec<String> = self.agents.iter()
            .filter(|e| {
                e.key() != MAIN_ACTOR // 主 agent 不休眠
                    && e.value().status == AgentState::Idle
                    && e.value().last_active.elapsed() >= timeout
            })
            .map(|e| e.key().clone())
            .collect();
        for key in candidates {
            // 复查：筛选到改写的间隙里可能已被派活（Running）——
            // 不复查会盖掉并发转态、丢掉活的 runtime
            let hibernated = {
                let Some(mut e) = self.agents.get_mut(&key) else { continue };
                if e.value().status != AgentState::Idle {
                    continue;
                }
                // 真休眠：销毁 runtime 对象（None 释放内存）。执行已结束，
                // runtime 的 Arc 只有成员表持有，置 None 即真正 drop
                e.value_mut().status = AgentState::Hibernated;
                e.value_mut().runtime = None;
                true
            };
            if hibernated
                && let Some(db) = self.exec.db.as_ref() {
                    crate::repo::agent_repo::update_status(db, &key, "hibernated", "");
                }
        }
    }

    /// 主 agent 给子 agent 派活 / 追加指令（send_to_agent 主→子方向）。
    /// 透明处理三态：Running 追加指令、Idle 起执行派活、
    /// Hibernated 唤醒（从流重放重建 runtime）再派活。唤醒对上层透明
    pub async fn send_to_sub_agent(
        self: &Arc<Self>,
        agent_id: &str,
        text: &str,
    ) -> Result<(), String> {
        let agent_id = self
            .resolve_agent(agent_id)
            .ok_or_else(|| format!("子 agent {agent_id} 不存在（传 id 或名字）"))?;
        let status = {
            let entry = self.agents.get(&agent_id)
                .ok_or_else(|| format!("子 agent {agent_id} 不存在"))?;
            entry.value().status.clone()
        };
        // 事件入流（来源 User：主 agent 是子的任务发起者）
        let msg = Message::user(text.to_string());
        self.exec.history(&agent_id).append(MAIN_ACTOR, &SessionEvent::Message { message: msg.clone(), source: Some(MessageSource::User) });

        match status {
            // 运行中：追加指令，执行下一轮看到（steer 语义）
            AgentState::Running | AgentState::WaitingApproval => {
                if let Some(rt) = self.agents.get(&agent_id).and_then(|e| e.value().runtime.clone()) {
                    rt.lock().await.context_manager.lock().await.append_message(msg, Some(MessageSource::User));
                }
            }
            // 待机：派活——注入 + 起执行
            AgentState::Idle => {
                let Some(runtime) = self.agents.get(&agent_id).and_then(|e| e.value().runtime.clone()) else {
                    return Err(format!("子 agent {agent_id} 状态异常"));
                };
                let cm = runtime.lock().await.context_manager.clone();
                cm.lock().await.append_message(msg, Some(MessageSource::User));
                if let Some(mut e) = self.agents.get_mut(&agent_id) {
                    e.value_mut().status = AgentState::Running;
                    e.value_mut().last_active = std::time::Instant::now();
                }
                self.rearm_sub_task(&agent_id, text).await;
                self.start_sub_loop(&runtime, &agent_id).await;
            }
            // 休眠：唤醒——从 session_events 流重放（Meta 恢复 config + derive 恢复 context）重建 runtime
            AgentState::Hibernated => {
                // 唤醒 = 从表实例化：最后一条 Meta 恢复配置，重放派生上下文
                let history = self.exec.history(&agent_id);
                let config = history.last_meta()
                    .map(|(_, cfg)| cfg)
                    .ok_or_else(|| "无 DB 或流无 Meta".to_string())?;
                let viewed = history.derive_messages();
                // 消息已在本函数开头写入子流，derive_messages 重放时已包含——
                // 不再向内存上下文重复 append（重复则唤醒后同一条指令出现两次）
                let runtime = Arc::new(Mutex::new(self.build_sub_runtime(
                    agent_id.clone(), config, viewed,
                ).await));
                if let Some(mut e) = self.agents.get_mut(&agent_id) {
                    e.value_mut().runtime = Some(runtime.clone());
                    e.value_mut().status = AgentState::Running;
                    e.value_mut().last_active = std::time::Instant::now();
                }
                self.rearm_sub_task(&agent_id, text).await;
                self.start_sub_loop(&runtime, &agent_id).await;
            }
            _ => {
                return Err(format!("子 agent {agent_id} 状态异常（{:?}）", status));
            }
        }
        Ok(())
    }

    /// 子 agent 发消息给主 agent（send_to_agent 子→主方向）：
    /// 询问或通告结束。注入主 agent 上下文
    pub async fn sub_send_to_main(self: &Arc<Self>, from_id: &str, text: &str) {
        let notice = format!("[sub agent {}] {text}", self.agent_label(from_id));
        self.exec.tools.task_registry().notify(crate::agent::tasks::Notice {
            session_id: self.id.clone(),
            text: notice,
            scheduled: false,
            source: MessageSource::SubAgent,
        });
    }
}

/// request_id 归一化：空串视为 None（旧协议 / 内存直连不带 id）
fn normalize_request_id(request_id: Option<String>) -> Option<String> {
    request_id.filter(|id| !id.is_empty())
}

/// 子 agent 名字规范化：去首尾空白；空 = 无名（空串）。上限 32 字符——
/// 名字是单行条上的短标签，不是句子（越界的截断，不报错）
fn normalize_agent_name(raw: Option<&str>) -> String {
    crate::util::truncate_chars(raw.unwrap_or("").trim(), 32)
}
