//! 输入侧：起轮、排队撤回、打断、投递入口（deliver 的调用方）
//!
//! 变化的理由：什么算一次用户输入、忙时怎么排队、打断后队列怎么接着发、机器
//! 通知怎么投进来——这些规则随交互语义变。忙闲与幂等判定仍在执行体的同一个入口
//!（AgentRuntime::deliver 里那把锁）完成，这里只负责拼好消息、带上工作租约、
//! 把结果翻译成会话错误。

use std::sync::Arc;

use wem_protocol::agent::config::main_agent_key;
use wem_protocol::agent::event::AgentEvent;
use wem_protocol::agent::message::{Message, MessageKind, MessageSender};
use wem_protocol::agent::run::QueuedInput;

use crate::agent::ledger::InputCommand;
use crate::agent::ledger::InputPersistFn;
use crate::agent::runtime::{AgentRuntime, Delivered, Delivery};
use crate::agent::sessions::MAIN_ACTOR;
use crate::agent::sessions::types::StartChatError;
use crate::agent::tasks::Notice;

use super::state::Session;

impl Session {
    /// 启动一轮对话。在线事件只进入本 Agent 的显式订阅流，不经过全局广播。
    /// 忙闲判定与幂等（request_id）判定都在 deliver 的同一把锁内原子完成：
    /// 空闲 → 置 Running + 换令牌起一轮；忙（Running/WaitingForUser）→ 按
    /// delivery 入队等待消费（02 末节：SessionBusy 只留给会话已销毁场景）；
    /// 同一 request_id 正在跑 → 幂等放行，已处理完 → 报重复。
    /// delivery 缺省 followUp（干完手头的再接）；steer = 下一个 step 生效
    pub async fn start_chat(
        &self,
        user_msg: String,
        request_id: Option<String>,
        delivery: Option<wem_protocol::agent::run::DeliveryMode>,
        attachments: Vec<String>,
    ) -> Result<(), StartChatError> {
        let run_lease = self.work_lease().await.ok_or(StartChatError::SessionBusy)?;
        let runtime = self.runtime();
        // 先构造完整消息（文本 + 物化附件；含文件 IO，锁外做一次，
        // 忙时入队与闲时直发共用）。文本空且无有效附件 = 无事发生
        let Some(message) = self.build_user_message(user_msg, &attachments).await else {
            return Ok(());
        };
        let normalized_request_id = normalize_request_id(request_id);

        // 唯一入口：忙闲与幂等都由执行体判定——忙则入队（这里只补一条排队
        // 提示），空闲则起一轮（run 结束即回 Idle，无完成回调）。幂等必须在
        // 入队的那把锁里判，所以不在外面先查一遍
        let mode = delivery.unwrap_or_default();
        let outcome = AgentRuntime::deliver(
            &runtime,
            &self.id,
            Delivery {
                message,
                source: wem_protocol::agent::run::InboundSource::User,
                mode,
                request_id: normalized_request_id,
                on_done: None,
                run_lease: Some(run_lease),
                wake: true,
            },
        )
        .await
        .map_err(StartChatError::EventLog)?;
        match outcome {
            // 同一条请求正在处理：幂等放行，不重复入队（重试方订阅本 agent
            // 的显式事件流即可收到那一轮的结果）
            Delivered::InFlight => return Ok(()),
            // 同一条请求已经处理完：拒绝重复
            Delivered::AlreadyProcessed => return Err(StartChatError::DuplicateRequestId),
            Delivered::Queued(_) | Delivered::Started(_) => {}
        }
        // 排队回执不发 SystemNotice：InputQueued 事件已携带排队信息（id / 文本 /
        // 来源 / 档位），TUI 的排队区据此渲染——再发一条文本通知就是同一事实
        // 走两条路，客户端还得靠猜前缀过滤（此前正是这样）
        self.signal_metadata();
        Ok(())
    }

    /// 撤回一条排队输入（回退编辑）：从 runtime 队列摘除、落销账事件
    ///（InputClaimed，重放/崩溃恢复不再重投），返回文本供客户端放回输入框。
    /// 只回文本——排队中的图片附件不随撤回返还（边缘场景，注释在此说明）
    pub async fn dequeue_input(&self, id: &str) -> Result<String, String> {
        let _lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能撤回排队输入".to_string())?;
        let persist: InputPersistFn = self
            .deps
            .main_input_persist_fn(main_agent_key(&self.id), self.id.clone());
        let (text, source) = {
            let runtime = self.runtime();
            let mut rt = runtime.lock().await;
            if !rt.pending.iter().any(|item| item.id == id) {
                return Err("排队条目不存在（可能已被消费）".to_string());
            }
            // 先销账、后摘队列：persist 失败（DB 层故障）提前返回时内存未动，
            // 账本与队列保持一致——重装载不会把已撤回的输入复活。确认存在
            // 与销账在同一把 runtime 锁内，中间没有消费窗口
            persist(InputCommand::Claim {
                ids: vec![id.to_string()],
            })?;
            let Some(input) = rt.dequeue(id) else {
                // 同一把锁内刚确认存在，dequeue 必定命中
                unreachable!("已确认条目存在，dequeue 不可能落空");
            };
            (
                input.message.text_content().unwrap_or_default().to_string(),
                input.source,
            )
        };
        let _ = self.main_agent.event_tx.send(AgentEvent::InputClaimed {
            id: id.to_string(),
            source,
        });
        self.signal_metadata();
        Ok(text)
    }

    /// 构造用户消息：文本 + 附件（物化进会话数据目录）。附件全无效时退化为
    /// 纯文本消息；文本空且无有效附件时返回 None（调用方跳过，无事发生）
    async fn build_user_message(
        &self,
        user_msg: String,
        attachments: &[String],
    ) -> Option<Message> {
        if attachments.is_empty() {
            return (!user_msg.trim().is_empty()).then_some(Message::user(user_msg));
        }
        let paths = self.materialize_uploads(attachments).await;
        let mut content: Vec<wem_protocol::agent::message::ContentBlock> = Vec::new();
        if !user_msg.trim().is_empty() {
            content.push(wem_protocol::agent::message::ContentBlock::Text { text: user_msg });
        }
        for p in paths {
            content.push(wem_protocol::agent::message::ContentBlock::Image { path: p });
        }
        (!content.is_empty()).then_some(Message::from_parts(
            MessageSender::new(MessageSender::USER),
            MessageKind::User,
            content,
        ))
    }

    /// 附件物化：复制进会话数据目录（原路径可能被移动/删除，历史里的图要
    /// 长期可引用）。仅接受图片扩展名；失败的跳过
    async fn materialize_uploads(&self, attachments: &[String]) -> Vec<String> {
        let dir = wem_protocol::paths::session_dir(&self.id).join("uploads");
        if let Err(error) = tokio::fs::create_dir_all(&dir).await {
            // 静默返回空列表会让模型只看到文字、用户以为图已发出——留痕
            tracing::warn!(session = %self.id, %error, path = %dir.display(), "附件目录创建失败，图片附件被丢弃");
            return Vec::new();
        }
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
            if wem_protocol::agent::message::ContentBlock::image_media_type(&src.to_string_lossy())
                .is_none()
            {
                continue;
            }
            let dst = dir.join(format!("{}.{}", uuid::Uuid::new_v4().simple(), ext));
            if tokio::fs::copy(src, &dst).await.is_ok() {
                out.push(dst.to_string_lossy().into_owned());
            }
        }
        out
    }

    /// 中止当前正在进行的轮次：取消的是 runtime 里「这一轮」的令牌，不是
    /// 会话本身——下一轮 start 会换新令牌，会话可继续用。
    ///
    /// 队列一条都不动。打断是「这一轮别跑了」，不是「我排的话不要了」——
    /// 本轮退出后 run 的收尾看见队列非空会自动起下一轮（见 PreparedRun::spawn_after
    /// 的收尾段），排着的消息按序投递出去。此前这里把「并入本轮」一档作废并
    /// 逐条广播 InputClaimed，实拍后果是「一打断，排队里的话就没了」
    pub async fn abort(&self) -> Result<(), String> {
        let _lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭".to_string())?;
        self.runtime().lock().await.cancel.cancel();
        self.signal_metadata();
        Ok(())
    }

    // ─── 投递入口（deliver 调用侧）───────────────

    /// 注入消息到主 agent 上下文并按需启动执行——所有非用户输入的
    /// 统一入口（通知监听 / 子 agent 落定汇报）。
    /// 忙（Running/WaitingForUser）：通知入队（上下文尾部可能有未闭合的
    /// tool_use，直接 append 会破坏配对相邻性），下一个 step 边界排干。
    /// 空闲：注入 + 起新执行。唤醒与否只看来源——进度报告只入队不唤醒。
    ///
    /// 投递档位用「并入当前轮」（NextStep）而不是「等本轮结束」：后台任务
    /// 完成、子 agent 交回都是**模型正在等的答案**——等整轮结束意味着本轮内
    /// 看不到，只能靠 task_output 反复轮询（浪费 token 且滞后）
    pub async fn inject_and_start(&self, notice: Notice) -> Result<(), String> {
        use wem_protocol::agent::run::DeliveryMode;
        let run_lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能投递通知".to_string())?;
        let runtime = self.runtime();
        // 唤醒与否只由来源决定：任务进度只排队（等下次本来就动起来的边界
        // 时看到），其余来源（任务完成 / 子 agent 汇报 / 定时 / 系统）都
        // 唤醒目标 agent。此前有一层「连续唤醒预算」（3 次封顶、用户输入
        // 重置）：预算耗尽后通知只入队不唤醒，agent 干等着没人叫醒——把
        // 「极端情况下可能多醒一次」换成了「确定性丢唤醒」，报告与完成
        // 通知全部滞留到用户下次说话（实拍子 agent 汇报丢失），且它的递减
        // 写法（then_some 立即求值）在预算归零时 usize 下溢 panic。自激
        // 循环的真正防线在别处：进度不唤醒、task_output 节流、提示词禁
        // 等待型任务、子 agent 可在等任务时结束本轮。删掉
        let wake = notice.source.wakes();
        if !wake {
            tracing::info!(source = %notice.source.label(), "通知只入队、不唤醒");
        }

        // 注入消息统一由 Notice::to_message 构造（来源标签打头 + identity 定
        // 消息身份，模型据此区分「用户说的」与「机器报的」）——与子 agent
        // 投递路径共用同一份拼写
        let msg = notice.to_message();
        AgentRuntime::deliver(
            &runtime,
            &self.id,
            Delivery {
                message: msg,
                source: notice.source,
                mode: DeliveryMode::Steer,
                request_id: None,
                on_done: None,
                run_lease: Some(run_lease),
                wake,
            },
        )
        .await?;
        Ok(())
    }

    /// 把通知送到指定的 owner agent；None 或 main 走主 agent。
    pub async fn inject_notice(self: &Arc<Self>, notice: Notice) -> Result<(), String> {
        let target = notice.target_agent_id.clone();
        match target.as_deref() {
            None | Some(MAIN_ACTOR) => self.inject_and_start(notice).await,
            Some(target) => self.deliver_to_sub_agent(target, notice).await,
        }
    }

    // ─── 排队输入视图 ───────────────────────────

    pub async fn queued_inputs(&self) -> Vec<QueuedInput> {
        let runtime = self.runtime();
        let rt = runtime.lock().await;
        rt.pending
            .iter()
            .map(|p| QueuedInput {
                id: p.id.clone(),
                text: p.message.text_content().unwrap_or_default().to_string(),
                timing: match p.timing {
                    crate::agent::runtime::DeliveryTiming::NextStep => "next_step".into(),
                    crate::agent::runtime::DeliveryTiming::NextTurn => "next_turn".into(),
                },
            })
            .collect()
    }
}

/// request_id 归一化：空串视为 None（旧协议 / 内存直连不带 id）
fn normalize_request_id(request_id: Option<String>) -> Option<String> {
    request_id.filter(|id| !id.is_empty())
}

#[cfg(test)]
mod tests {
    use wem_protocol::agent::config::AgentConfig;

    use crate::agent::sessions::manager::SessionManager;

    /// 排队投递：忙时 start_chat 入队（不拒绝）；abort **一条都不清**（打断
    /// 只是让这一轮别跑了，排的话下一轮照发）；终止判定把两档一次取尽且保序
    #[tokio::test]
    async fn busy_send_queues_and_abort_keeps_all_for_next_turn() {
        use crate::agent::runtime::DeliveryTiming;
        use wem_protocol::agent::event::AgentRunState;
        use wem_protocol::agent::run::DeliveryMode;

        let mgr = SessionManager::new();
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        let runtime = mgr.get_session(&id).unwrap().runtime();
        let session = mgr.get_session(&id).unwrap();

        // 置忙（模拟进行中的轮次）
        runtime.lock().await.set_state(AgentRunState::Running);

        // 混排：先「等本轮结束」，再「并入当前轮」，最后再一条「等本轮结束」
        session
            .start_chat("later task".into(), None, None, Vec::new())
            .await
            .unwrap();
        session
            .start_chat(
                "stop touching tests".into(),
                None,
                Some(DeliveryMode::Steer),
                Vec::new(),
            )
            .await
            .unwrap();
        session
            .start_chat("also later".into(), None, None, Vec::new())
            .await
            .unwrap();
        {
            let rt = runtime.lock().await;
            assert_eq!(rt.pending.len(), 3, "三条都进同一条待投递队列");
            assert_eq!(
                rt.pending[0].timing,
                DeliveryTiming::NextTurn,
                "缺省是等本轮结束"
            );
            assert_eq!(
                rt.pending[1].timing,
                DeliveryTiming::NextStep,
                "steer 是并入当前轮"
            );
            assert_eq!(rt.pending[2].timing, DeliveryTiming::NextTurn);
        }

        // abort：队列原样保留——排着的消息由下一轮按序发出去
        session.abort().await.unwrap();
        {
            let mut rt = runtime.lock().await;
            assert_eq!(
                rt.pending.len(),
                3,
                "打断不清队列（此前把 steer 一档作废，实拍「一打断就丢话」）"
            );
            // 下一轮起轮时整队提档，按序投递
            let drained = rt.drain_pending();
            assert_eq!(drained.len(), 3);
            assert_eq!(drained[0].message.text_content(), Some("later task"));
            assert_eq!(
                drained[1].message.text_content(),
                Some("stop touching tests"),
                "被打断时排着的那句仍在队里、位置不变"
            );
            assert_eq!(drained[2].message.text_content(), Some("also later"));
            assert!(rt.drain_pending().is_empty(), "再取为空");
        }

        // 兜底：steer 没赶上 step 边界（收尾窗口）时，终止判定也要一起
        // 取走，不滞留到下次发送
        runtime.lock().await.set_state(AgentRunState::Running);
        session
            .start_chat(
                "steer me".into(),
                None,
                Some(DeliveryMode::Steer),
                Vec::new(),
            )
            .await
            .unwrap();
        session
            .start_chat("follow me".into(), None, None, Vec::new())
            .await
            .unwrap();
        let drained = runtime.lock().await.drain_pending();
        assert_eq!(drained.len(), 2, "两档混排一次取尽且保序");
        assert_eq!(drained[0].message.text_content(), Some("steer me"));
        assert_eq!(drained[1].message.text_content(), Some("follow me"));
    }
}
