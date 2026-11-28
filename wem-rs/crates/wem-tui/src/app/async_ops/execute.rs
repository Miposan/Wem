//! 每条命令对应的一次后端调用。

use std::sync::Arc;

use wem_protocol::wire::agent::event::QuestionResolution;
use wem_protocol::wire::agent::permission::ApprovalDecision;

use super::command::{BackendCommand, CommandOutcome, StopResult};

use crate::app::ObserveTarget;
use crate::daemon_api::DaemonApi;

pub(super) async fn execute(client: Arc<dyn DaemonApi>, command: BackendCommand) -> CommandOutcome {
    match command {
        BackendCommand::Abort { session_id } => {
            CommandOutcome::Aborted(client.abort_session(&session_id).await)
        }
        BackendCommand::Chat {
            session_id,
            working_dir,
            text,
        } => {
            let (text, attachments) = crate::app::split_image_refs(&text, &working_dir);
            if text.trim().is_empty() && attachments.is_empty() {
                return CommandOutcome::ChatStarted(Err("消息为空".into()));
            }
            let ide_context =
                crate::ide_context::fetch_ide_context(&working_dir.to_string_lossy()).await;
            if let Some(ide) = ide_context {
                use crate::ide_context::ContextFragment as _;
                let _ = client
                    .update_context(
                        &session_id,
                        &wem_protocol::wire::agent::context::UserContext {
                            ide_context: Some(ide.render()),
                        },
                    )
                    .await;
            }
            let request_id = format!("cli-{}", uuid::Uuid::now_v7());
            // 忙时投递一律 steer：下一个 step 边界并入当前轮（模型本轮就看到），
            // 不干等整轮跑完——长任务期间用户的消息才「及时」。空闲时无影响
            let result = client
                .start_chat(
                    &session_id,
                    crate::daemon_api::StartChatRequest {
                        message: text,
                        request_id,
                        delivery: wem_protocol::wire::agent::run::DeliveryMode::Steer,
                        attachments,
                    },
                )
                .await;
            CommandOutcome::ChatStarted(result)
        }
        BackendCommand::SubAgentChat {
            session_id,
            agent_id,
            text,
        } => {
            let result = client
                .send_to_sub_agent(&session_id, &agent_id, &text)
                .await;
            CommandOutcome::SubAgentMessageSent {
                agent_id,
                text,
                result,
            }
        }
        BackendCommand::Permission {
            session_id,
            approval_id,
            decision,
        } => {
            let label = match &decision {
                ApprovalDecision::AllowOnce => "✓ 已允许".to_string(),
                ApprovalDecision::AllowAlways { .. } => "✓ 已允许（始终）".to_string(),
                ApprovalDecision::Deny => "✗ 已拒绝".to_string(),
                ApprovalDecision::DenyAlways { .. } => "✗ 已拒绝（始终）".to_string(),
            };
            let result = client
                .resolve_permission(&session_id, &approval_id, &decision)
                .await;
            CommandOutcome::PermissionResolved {
                approval_id,
                label,
                result,
            }
        }
        BackendCommand::Question { session_id, reply } => {
            // 「已回答」只在用户真的选了才说：自动继续是引擎按推荐项兜底，
            // 说成「用户已回答」会让对话流骗人
            let label = match reply.resolution {
                QuestionResolution::Answered => format!("✓ 已回答（{} 问）", reply.answers.len()),
                QuestionResolution::Auto => {
                    format!("⏱ 未作答，已按推荐项自动继续（{} 问）", reply.answers.len())
                }
                QuestionResolution::Dismissed => "（放弃作答）".to_string(),
            };
            let result = client.resolve_question(&session_id, reply).await;
            CommandOutcome::QuestionResolved { label, result }
        }
        BackendCommand::LoadSession { session_id } => {
            let result = client.subscribe_session(&session_id).await.map(Box::new);
            CommandOutcome::SessionLoaded { session_id, result }
        }
        BackendCommand::CreateSession { request } => {
            CommandOutcome::SessionCreated(client.create_session(Some(request)).await)
        }
        BackendCommand::DestroySession { session_id } => {
            let result = client.destroy_session(&session_id).await;
            CommandOutcome::SessionDestroyed { session_id, result }
        }
        BackendCommand::ListSessions { folder } => {
            let result = client.list_session_summaries(folder.as_deref()).await;
            CommandOutcome::SessionsListed { folder, result }
        }
        BackendCommand::SetModel {
            session_id,
            agent_id,
            model,
        } => {
            let result = client
                .set_session_model(&session_id, agent_id.as_deref(), &model)
                .await;
            CommandOutcome::ModelSet {
                agent_id,
                model,
                result,
            }
        }
        BackendCommand::SetDefaultModel { model } => {
            let payload = serde_json::json!({ "default_model": model });
            let result = client.write_agent_settings(&payload).await;
            CommandOutcome::DefaultModelSet { model, result }
        }
        BackendCommand::Dequeue { session_id, ids } => {
            let mut items = Vec::with_capacity(ids.len());
            for id in ids {
                // 逐条记结果而不是吞掉失败：失败的那条要原样留在客户端排队区
                let result = client.dequeue_input(&session_id, &id).await;
                items.push((id, result));
            }
            CommandOutcome::QueueReclaimed(items)
        }
        BackendCommand::Clear { session_id } => {
            CommandOutcome::SessionCleared(client.clear_session(&session_id).await)
        }
        BackendCommand::Search { session_id, query } => {
            let result = client.search_history(&session_id, &query).await;
            CommandOutcome::HistorySearched { query, result }
        }
        BackendCommand::RewindPoints { session_id } => {
            CommandOutcome::RewindPointsLoaded(client.list_rewind_points(&session_id).await)
        }
        BackendCommand::Rewind {
            session_id,
            point_id,
        } => CommandOutcome::RewindApplied(
            client
                .rewind_conversation(&session_id, &point_id, "tui rewind")
                .await,
        ),
        BackendCommand::Stats => CommandOutcome::StatsLoaded(client.stats().await),
        BackendCommand::Permissions { session_id } => {
            CommandOutcome::PermissionsLoaded(client.list_permissions(&session_id).await)
        }
        BackendCommand::Compact { session_id } => {
            CommandOutcome::CompactionFinished(client.compact(&session_id).await)
        }
        BackendCommand::Diff { working_dir } => {
            let out = tokio::task::spawn_blocking(move || {
                let stat = std::process::Command::new("git")
                    .args(["diff", "--stat", "HEAD"])
                    .current_dir(&working_dir)
                    .output()
                    .ok()?;
                let untracked = std::process::Command::new("git")
                    .args(["status", "--porcelain"])
                    .current_dir(&working_dir)
                    .output()
                    .ok()?;
                let stat_s = String::from_utf8_lossy(&stat.stdout).trim().to_string();
                let untracked_s = String::from_utf8_lossy(&untracked.stdout)
                    .lines()
                    .filter(|line| line.starts_with("??"))
                    .collect::<Vec<_>>()
                    .join(
                        "
",
                    );
                let mut parts = Vec::new();
                if !stat_s.is_empty() {
                    parts.push(stat_s);
                }
                if !untracked_s.is_empty() {
                    parts.push(format!(
                        "untracked:
{untracked_s}"
                    ));
                }
                (!parts.is_empty()).then(|| {
                    parts.join(
                        "
",
                    )
                })
            })
            .await
            .unwrap_or(None);
            CommandOutcome::DiffFinished(out)
        }
        BackendCommand::ReadAgentConfig => {
            CommandOutcome::AgentConfigLoaded(client.read_agent_settings().await)
        }
        BackendCommand::ReadMcpFailures => {
            CommandOutcome::McpFailuresLoaded(client.mcp_failures().await)
        }
        BackendCommand::WriteAgentConfig {
            session_id,
            agent,
            old_default,
        } => {
            let write = client.write_agent_settings(&agent).await;
            if write.is_err() {
                return CommandOutcome::ConfigSaved {
                    write,
                    refreshed: None,
                    models: None,
                    switched: None,
                };
            }
            let refreshed = client.read_agent_settings().await.ok();
            let models = client.list_models().await.ok();
            let new_default = refreshed
                .as_ref()
                .and_then(|agent| agent.get("default_model"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_string();
            let switched = if !session_id.is_empty()
                && old_default != new_default
                && !new_default.is_empty()
                && models
                    .as_ref()
                    .is_some_and(|models| models.iter().any(|model| model == &new_default))
            {
                Some((
                    new_default.clone(),
                    // 配置表单换的是全局默认模型：会话级跟进只对主 agent 有意义
                    //（子 agent 的模型是按 agent 独立的事，表单不管）
                    client
                        .set_session_model(&session_id, None, &new_default)
                        .await,
                ))
            } else {
                None
            };
            CommandOutcome::ConfigSaved {
                write,
                refreshed,
                models,
                switched,
            }
        }
        BackendCommand::ProviderModels { provider } => {
            CommandOutcome::ProviderModelsLoaded(client.list_provider_models(&provider).await)
        }
        BackendCommand::AgentArchive {
            session_id,
            agent_id,
        } => {
            let result = client
                .agent_history(&session_id, &agent_id, None, 200)
                .await;
            CommandOutcome::AgentArchiveLoaded { agent_id, result }
        }
        BackendCommand::OlderHistory {
            session_id,
            agent_id,
            cursor,
        } => {
            // 一页 80 条，与本地扩页的粒度一致：翻一次等于一屏多
            let result = client
                .agent_history(&session_id, &agent_id, Some(&cursor), 80)
                .await;
            CommandOutcome::OlderHistoryLoaded(result)
        }
        BackendCommand::ContextSnapshot {
            session_id,
            agent_id,
        } => CommandOutcome::ContextSnapshotLoaded(
            client.context_snapshot(&session_id, &agent_id).await,
        ),
        BackendCommand::TaskOutput {
            session_id,
            task_id,
            offset,
        } => {
            let result = client.task_output(&session_id, &task_id, offset).await;
            CommandOutcome::TaskOutputLoaded { task_id, result }
        }
        BackendCommand::StopObserved { session_id, target } => {
            let result = match &target {
                ObserveTarget::Sub(agent_id) => client
                    .cancel_agent(&session_id, agent_id)
                    .await
                    .map(|()| StopResult::SubAgentCancelled),
                ObserveTarget::Task(task_id) => client
                    .terminate_task(&session_id, task_id)
                    .await
                    .map(|terminated| {
                        if terminated {
                            StopResult::TaskTerminated
                        } else {
                            StopResult::TaskAlreadySettled
                        }
                    }),
                // Main 不可达：request_stop 已挡 Main（臂只为 match 完备性保留）
                ObserveTarget::Main => Ok(StopResult::TaskAlreadySettled),
            };
            CommandOutcome::StopFinished { target, result }
        }
    }
}
