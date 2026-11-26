//! 对话事实：清空、回退（编辑快照 / 对话）、手动压缩、历史与目录列举
//!
//! 变化的理由：用户怎么整理自己的对话——清空、退回某个点、压缩、翻历史。
//! 这里每一处都同时动持久事实（消息流事件）与内存窗口，两者必须成对。

use std::sync::Arc;

use tokio::sync::Mutex;

use wem_protocol::agent::config::main_agent_key;
use wem_protocol::agent::event::{AgentEvent, AgentRunState};
use wem_protocol::agent::message::{Message, MessageKind, MessageSender};
use wem_protocol::agent::rewind::{RewindPoint, RewindPointKind};

use crate::agent::ledger::HistoryWrite;
use crate::agent::ledger::PersistFn;
use crate::agent::runtime::AgentRuntime;

use super::state::Session;

/// 手动占用运行态时的兜底复位。正常路径会先同步复位再 disarm；
/// 只有「future 被取消 / 压缩内 panic」这类走不到末尾的情形才由 Drop 兜底，
/// 避免会话永久停在 Running（之后用户消息只会静默入队、没人起轮）
struct RunPlaceholder {
    runtime: Arc<Mutex<AgentRuntime>>,
    armed: bool,
}

impl RunPlaceholder {
    fn new(runtime: Arc<Mutex<AgentRuntime>>) -> Self {
        Self {
            runtime,
            armed: true,
        }
    }

    /// 正常路径已自行复位：撤销兜底，避免重复写状态
    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for RunPlaceholder {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let runtime = self.runtime.clone();
        // Drop 里不能 await：交给后台任务复位，保证取消路径也生效
        tokio::spawn(async move {
            runtime.lock().await.set_state(AgentRunState::Idle);
        });
    }
}

impl Session {
    /// 检索客户端当前时间线；压缩边界保留，清空与回退已经应用。
    pub fn search_history(&self, query: &str, limit: usize) -> Vec<String> {
        self.agent_message_log()
            .search_timeline(query, limit)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|message| message.text_content().map(str::to_string))
            .collect()
    }

    /// 列出本会话的编辑快照点（/rewind 的列表数据源；按时间倒序）
    pub fn list_snapshots(&self) -> Vec<(String, crate::agent::snapshots::SnapshotManifest)> {
        crate::agent::snapshots::SnapshotStore::new(&self.id).list_points()
    }

    /// 列工作目录（或其中某子目录）的一层内容（session.list_files RPC；
    /// webview 的 @ 文件候选数据源）。只允许工作目录内；隐藏文件跳过
    ///（对齐桌面端 fs:readdir 的行为）；一层最多 200 条
    pub async fn list_files(
        &self,
        subdir: Option<&str>,
    ) -> Result<Vec<crate::agent::sessions::types::DirEntryInfo>, String> {
        let runtime = self.runtime();
        let wd = {
            let rt = runtime.lock().await;
            rt.config.working_dir.clone()
        };
        let wd = tokio::fs::canonicalize(&wd)
            .await
            .map_err(|e| format!("读取工作目录失败：{e}"))?;
        let requested = match subdir {
            Some(s) if !s.is_empty() => {
                // 相对 = 工作目录下；绝对 = 原样（仍须在工作目录内——
                // webview 的 readdir 调用面传绝对路径）
                let p = std::path::Path::new(s);
                let joined = if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    wd.join(p)
                };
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
            _ => wd.clone(),
        };
        let base = tokio::fs::canonicalize(&requested)
            .await
            .map_err(|e| format!("读取目录失败：{e}"))?;
        if !base.starts_with(&wd) {
            return Err("路径在工作目录之外".to_string());
        }
        let mut entries = tokio::fs::read_dir(&base)
            .await
            .map_err(|e| format!("读取目录失败：{e}"))?;
        let mut out = Vec::new();
        while let Ok(Some(entry)) = entries.next_entry().await {
            // 隐藏文件跳过（与桌面端 main 的 fs:readdir 一致）
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let Ok(ft) = entry.file_type().await else {
                continue;
            };
            out.push(crate::agent::sessions::types::DirEntryInfo {
                name: entry.file_name().to_string_lossy().into_owned(),
                path: entry.path().to_string_lossy().into_owned(),
                is_directory: ft.is_dir(),
                is_file: ft.is_file(),
            });
            if out.len() >= 400 {
                break;
            }
        }
        // 先排序再截断（目录在前，同组按名排序——与桌面端一致）。
        // 先截后排只对任意子集成立：目录多时截断发生在 readdir 顺序里，
        // 排在后面的文件整组被漏掉
        out.sort_by(|a, b| {
            b.is_directory
                .cmp(&a.is_directory)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        out.truncate(200);
        Ok(out)
    }

    // ─── 回退点（编辑快照 + 对话回退）───────────

    /// 当前可用的统一回退点：先从有效对话派生安全边界，再把该轮编辑快照
    /// 绑定到最近的用户消息边界。快照时间晚于用户消息、早于下一次用户输入，
    /// 因此恢复语义是“保留这次请求，撤掉这轮执行过程与文件改动”。
    fn bound_rewind_candidates(
        &self,
    ) -> Result<Vec<crate::repo::session_repo::RewindCandidate>, String> {
        let mut candidates = self.agent_message_log().rewind_candidates()?;
        let mut snapshots = self.list_snapshots();
        snapshots.reverse();
        for (point_id, manifest) in snapshots {
            let Some(target) = candidates
                .iter_mut()
                .filter(|point| {
                    point.point.kind == RewindPointKind::UserMessage
                        && point.point.created_at <= manifest.created_at
                })
                .max_by_key(|point| point.target_seq)
            else {
                continue;
            };
            target.point.snapshot_point = Some(point_id);
            target.point.files = manifest.files.into_iter().map(|entry| entry.path).collect();
        }
        Ok(candidates)
    }

    /// 回退点是历史投影；读不出来就是读不出来，不能拿空列表冒充「没有回退点」。
    pub fn list_rewind_points(&self) -> Result<Vec<RewindPoint>, String> {
        Ok(self
            .bound_rewind_candidates()?
            .into_iter()
            .map(|candidate| candidate.point)
            .collect())
    }

    fn rewind_candidate(
        &self,
        point_id: &str,
    ) -> Result<Option<crate::repo::session_repo::RewindCandidate>, String> {
        let candidates = self.bound_rewind_candidates()?;
        Ok(candidates
            .into_iter()
            .find(|candidate| candidate.point.id == point_id))
    }

    /// 恢复编辑快照：先把当前状态另存为可再撤销点，再写回旧文件。
    /// 只做文件侧动作，不写对话事实；调用方决定这是纯文件回退还是统一回退。
    fn restore_snapshot(&self, point: &str) -> Result<usize, String> {
        let store = crate::agent::snapshots::SnapshotStore::new(&self.id);
        let manifest = store
            .list_points()
            .into_iter()
            .find(|(id, _)| id == point)
            .map(|(_, manifest)| manifest)
            .ok_or_else(|| format!("快照点不存在：{point}"))?;
        if let Some(undo) = store.open_point() {
            for entry in &manifest.files {
                store.save_file(&undo, std::path::Path::new(&entry.path));
            }
        }
        store.restore(point)
    }

    /// 纯文件快照回退。模型会收到一条系统消息，但对话投影不截断。
    pub async fn rewind_to_snapshot(&self, point: &str) -> Result<usize, String> {
        let _lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能回退快照".to_string())?;
        let restored = self.restore_snapshot(point)?;
        // 撤销是重要状态变化：告知模型（它对自己改动被撤销应有感知，
        // 否则会基于错误认知继续干活）与 UI
        let notice = format!("已撤销到快照点 {point}（恢复 {restored} 个文件；本次撤销可再撤销）");
        // 持久事实：模型在后续轮次也要知道自己改动的文件被回退了
        let msg = Message::from_parts(
            MessageSender::new(MessageSender::SYSTEM),
            MessageKind::Notice,
            vec![wem_protocol::agent::message::ContentBlock::Text {
                text: notice.clone(),
            }],
        );
        self.agent_message_log().append(&msg)?;
        // 内存窗口同步：主 agent 立即看到这条系统消息
        {
            let runtime = self.runtime();
            let rt = runtime.lock().await;
            rt.context_manager.lock().await.append_message(msg);
        }
        let _ = self
            .main_agent
            .event_tx
            .send(AgentEvent::SystemNotice { text: notice });
        Ok(restored)
    }

    /// 对话回退（rewind）：把有效历史截回 target_seq（含），之后可以继续聊。
    /// 只追加一条 Rewound 事件，不物理删除任何行——旧消息仍在盘上，派生时被
    /// 折叠掉。回退前校验：会话空闲、目标落在已有事件之前、截断点不拆散工具配对。
    pub async fn rewind_conversation(&self, point_id: &str, reason: &str) -> Result<(), String> {
        let _lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能回退对话".to_string())?;
        // 全程持有主运行锁：从空闲检查到内存窗口重建之间不允许新 Run 插进来。
        // 回退会改变“哪些事实属于当前世界”，与执行现场交错会出现旧任务写新视图。
        let runtime = self.runtime();
        let rt = runtime.lock().await;
        if rt.is_busy() {
            return Err(format!(
                "会话正在运行（{:?}），先等这轮结束再回退",
                rt.state
            ));
        }
        if !rt.pending.is_empty() {
            return Err("还有排队中的输入，先处理或撤回再回退".to_string());
        }
        if rt.pending_interaction.is_some() {
            return Err("还有待处理的审批或提问，先处理再回退".to_string());
        }
        if self
            .execution
            .tasks
            .list()
            .iter()
            .any(|task| matches!(task.status, crate::agent::tasks::TaskStatus::Running))
        {
            return Err("还有正在运行的后台任务，先终止或等它结束再回退".to_string());
        }
        if !self.sub_agents.is_empty() {
            return Err("还有未释放子 agent，先释放后再回退".to_string());
        }

        let history = self.agent_message_log();
        let candidate = self
            .rewind_candidate(point_id)?
            .ok_or_else(|| format!("回退点不存在或已失效：{point_id}"))?;
        let target_seq = candidate.target_seq;
        let snapshot_point = candidate.point.snapshot_point;
        let max = history
            .max_seq()?
            .ok_or_else(|| "会话还没有可回退的事件".to_string())?;
        if target_seq < 0 || target_seq > max {
            return Err(format!(
                "回退点必须是已有事件（当前最大序号 {max}，目标 {target_seq}）"
            ));
        }
        if !history.rewind_target_visible(target_seq)? {
            return Err("回退点不在当前对话里，不能复活已被回退的内容".to_string());
        }

        // 截断后的模型视角要先检查工具配对：拆散 tool_use↔tool_result 会让
        // Anthropic/DeepSeek 端点 400
        let projected = history.effective_messages_up_to(target_seq)?;
        if !crate::repo::session_repo::tool_pairs_complete(&projected) {
            return Err(
                "回退点落在一次工具调用的中间，会拆散工具调用与结果；换到本轮开始前".to_string(),
            );
        }

        let store = crate::agent::snapshots::SnapshotStore::new(&self.id);
        let restore = match snapshot_point.as_ref() {
            Some(point) => {
                let (intent, restored) = store.begin_restore(point, target_seq, max)?;
                Some((intent, restored))
            }
            None => None,
        };
        let restored_files = restore.as_ref().map_or(0, |(_, count)| *count);

        // 模型也需要知道用户放弃了后续走向；这条消息随 Rewound 之后进入
        // 新的有效视图，不包含被回退掉的未来内容。
        let notice = Message::from_parts(
            MessageSender::new(MessageSender::SYSTEM),
            MessageKind::Notice,
            vec![wem_protocol::agent::message::ContentBlock::Text {
                text: if restored_files == 0 {
                    "对话已回退到指定位置，后续内容不再作为上下文。".to_string()
                } else {
                    format!(
                        "对话已回退到指定位置，并恢复 {restored_files} 个文件；后续内容不再作为上下文。"
                    )
                },
            }],
        );

        if let Err(error) = history.write(&HistoryWrite::Rewind {
            target_seq,
            snapshot_point,
            reason: reason.to_string(),
            notice,
        }) {
            if let Some((intent, _)) = restore {
                if let Err(rollback_error) = store.rollback_restore_intent(&intent) {
                    tracing::error!(session = %self.id, %rollback_error, "回退失败后恢复文件失败");
                } else {
                    store.finish_restore(&intent);
                }
            }
            return Err(error);
        }
        if let Some((intent, _)) = restore {
            store.finish_restore(&intent);
        }

        // 内存窗口同步：清空计量 / 压缩状态后填入回退后的有效视图
        let new_view = history.effective_messages()?;
        let mut cm = rt.context_manager.lock().await;
        cm.clear_conversation();
        cm.set_messages(new_view);

        let _ = self.main_agent.event_tx.send(AgentEvent::SystemNotice {
            text: if restored_files == 0 {
                "已回退对话，被回退的内容不再进入后续上下文".to_string()
            } else {
                format!("已回退对话，并恢复 {restored_files} 个文件")
            },
        });
        Ok(())
    }

    // ─── 压缩与清空 ─────────────────────────────

    /// 手动触发压缩（/compact 命令用）。走与自动压缩同一条 compact 管线。
    /// 与执行互斥：自动压缩在执行间隙执行，手动压缩必须避开进行中的
    /// 执行——检查与占位在同一把 runtime 锁内完成（start_chat 的检查+置
    /// Running 也在锁内），压缩期间新执行被 SessionBusy 拒绝
    pub async fn force_compact(&self) -> Result<(), String> {
        let _lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能压缩".to_string())?;
        let runtime = self.runtime();
        let cm = {
            let mut rt = runtime.lock().await;
            if rt.is_busy() || !rt.pending.is_empty() {
                return Err("会话空闲且没有排队输入后才能压缩".to_string());
            }
            // 占位（不发事件）：压缩期间 start_chat 因 Running 拒绝新执行
            rt.set_state(AgentRunState::Running);
            rt.context_manager.clone()
        };
        // 占位必须由 RAII 收尾：这条 future 可能被取消（RPC 断开）或在压缩里
        // panic，天真的「末尾复位」一旦走不到，会话就永久停在 Running，
        // 之后用户消息只会静默入队、没有人起轮
        let placeholder = RunPlaceholder::new(runtime.clone());

        // 路由：policy.compact_model 优先（provider 成对换；对齐后台压缩的路由），
        // 未配置或查不到回退会话当前模型
        let agent_config = runtime.lock().await.config.clone();
        let session_model = agent_config.model.clone();
        let compact_model = cm.lock().await.policy().compact_model.clone();
        let route = {
            let registry = self.deps.models.read().unwrap_or_else(|e| e.into_inner());
            match compact_model.filter(|m| registry.resolve(m).is_some()) {
                Some(m) => registry.resolve_route(&m, &agent_config),
                None => registry.resolve_route(&session_model, &agent_config),
            }
        };
        let persist: PersistFn = self
            .deps
            .main_persist_fn(main_agent_key(&self.id), self.id.clone());
        let result = match route {
            Ok((_model, provider)) => {
                cm.lock()
                    .await
                    .compact(provider.as_ref(), &persist, None)
                    .await
            }
            Err(e) => Err(e),
        };
        // 正常路径同步复位（调用方紧接着就能起新一轮），并撤掉兜底
        runtime.lock().await.set_state(AgentRunState::Idle);
        placeholder.disarm();
        result
    }

    /// 清空对话（/clear）：先往流里写清空边界（持久事实），再清内存上下文。
    /// 只清内存会让「界面空了、恢复后又全回来」；只写事件不清内存则这一轮请求
    /// 还带着旧历史——曾经就是这样：清空后第一条消息仍撞同一个 400
    pub async fn clear_conversation(&self) -> Result<(), String> {
        let _lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能清空".to_string())?;
        let runtime = self.runtime();
        {
            let rt = runtime.lock().await;
            if rt.is_busy() || !rt.pending.is_empty() {
                return Err("会话空闲且没有排队输入后才能清空".to_string());
            }
            let cm = rt.context_manager.clone();
            // 先放 runtime 锁再锁 cm：两把锁嵌套会在压缩占着 cm 时把
            // start_chat / 通知注入一起拖住
            drop(rt);
            self.agent_message_log().write(&HistoryWrite::Clear)?;
            cm.lock().await.clear_conversation();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use wem_protocol::agent::config::AgentConfig;

    use crate::agent::sessions::manager::{SessionManager, SessionManagerConfig};

    #[tokio::test]
    async fn rewind_point_binds_snapshot_and_restores_conversation()
    -> Result<(), Box<dyn std::error::Error>> {
        let mgr = SessionManager::with_db(
            crate::repo::init_memory_db(),
            SessionManagerConfig::default(),
            crate::agent::provider::ModelRegistry::empty(),
            crate::agent::tools::ToolRegistry::new(),
            crate::agent::hooks::HookEngine::new(Vec::new()),
        );
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        let session = mgr.get_session(&id).unwrap();
        let history = session.agent_message_log();

        history.append(&wem_protocol::agent::message::Message::user("帮我改文件"))?;
        history.append(&wem_protocol::agent::message::Message::assistant(
            "已经改完",
        ))?;

        let dir = std::env::temp_dir().join(format!("wem_rewind_bind_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.txt");
        std::fs::write(&file, "original").unwrap();

        let store = crate::agent::snapshots::SnapshotStore::new(&id);
        let point = store.open_point().unwrap();
        store.save_file(&point, &file);
        std::fs::write(&file, "changed").unwrap();

        let points = session.list_rewind_points().unwrap();
        let target = points
            .iter()
            .find(|point| point.snapshot_point.is_some())
            .expect("快照应绑定到用户消息边界");
        assert_eq!(target.files, vec![file.to_string_lossy().to_string()]);

        session
            .rewind_conversation(&target.id, "test rewind")
            .await
            .unwrap();

        assert_eq!(std::fs::read_to_string(&file).unwrap(), "original");
        let effective = history.effective_messages()?;
        let texts: Vec<&str> = effective.iter().filter_map(|m| m.text_content()).collect();
        assert!(
            texts.iter().any(|text| text.contains("帮我改文件")),
            "目标边界前的用户消息应保留"
        );
        assert!(
            !texts.iter().any(|text| text.contains("已经改完")),
            "目标边界后的助手消息应被遮蔽"
        );

        // 第一次恢复前保存的是 changed；再次选择同一边界应把这份“回退前状态”
        // 拿回来，用户可以反向撤销。
        session
            .rewind_conversation(&target.id, "undo rewind")
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "changed");

        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(wem_protocol::paths::session_dir(&id)).ok();
        Ok(())
    }

    #[tokio::test]
    async fn rewind_rejects_running_conversation() {
        let mgr = SessionManager::new();
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        let runtime = mgr.get_session(&id).unwrap().runtime();
        runtime
            .lock()
            .await
            .set_state(wem_protocol::agent::event::AgentRunState::Running);

        let session = mgr.get_session(&id).unwrap();
        let err = session
            .rewind_conversation("seq-0", "too busy")
            .await
            .expect_err("运行中不允许回退");
        assert!(err.contains("正在运行"), "错误应说明会话仍在运行：{err}");
    }
}
