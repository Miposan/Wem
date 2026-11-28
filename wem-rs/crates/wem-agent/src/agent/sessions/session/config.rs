//! 配置落库：模型、思考档位、来源开关与持久化
//!
//! 变化的理由：可调的旋钮会变（模型、思考档位、可选来源）；落库纪律不变——
//! 运行时锁只包住「读旧值 + 写新值」，持久层 IO 在锁外，失败再取锁回滚。

use wem_protocol::settings::main_agent_key;
use wem_protocol::wire::agent::config::AgentConfig;
use wem_protocol::wire::agent::kind::{AgentKind, MAIN_AGENT_ID};

use crate::agent::tools::ToolRole;

use super::state::Session;

impl Session {
    /// 切换模型。agent_id 缺省（或 main）= 主 agent；其余按现有寻址规则
    ///（id 或派发时给的名字）解析成子 agent 成员。
    ///
    /// 生效时机是下一轮：每轮开头的 resolve_turn_model 重新读 config，本轮
    /// 已冻结的模型与窗口不变——所以这里既不打断运行中的一轮，也不为它失败
    /// 回滚。成功后推一次元数据，roster 里的 model 随之更新（界面芯片跟上）
    pub async fn set_agent_model(
        &self,
        agent_id: Option<&str>,
        model: String,
    ) -> Result<(), String> {
        let _lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能切换模型".to_string())?;
        let target = match agent_id.map(str::trim).filter(|id| !id.is_empty()) {
            None => MAIN_AGENT_ID.to_string(),
            Some(needle) => self
                .resolve_agent(needle)
                .await
                .ok_or_else(|| format!("agent {needle} 不存在"))?,
        };
        let model = self.registered_model(model)?;
        if target == MAIN_AGENT_ID {
            self.set_main_model(model).await?;
        } else {
            self.set_sub_model(&target, model).await?;
        }
        self.signal_metadata();
        Ok(())
    }

    /// 模型名的唯一入口校验：空串落全局默认，未注册当场拒绝（配置里留一个
    /// 路由不了的名字，之后每轮都只是「模型未注册」的失败轮）
    fn registered_model(&self, model: String) -> Result<String, String> {
        let registry = self.deps.models.read().unwrap_or_else(|e| e.into_inner());
        let model = registry.resolve_window(&model).0.to_string();
        if registry.resolve(&model).is_none() {
            return Err(format!("模型 '{model}' 未注册（无对应 provider 端点）"));
        }
        Ok(model)
    }

    async fn set_main_model(&self, model: String) -> Result<(), String> {
        let runtime = self.runtime();
        let (old_config, new_config) = {
            let mut rt = runtime.lock().await;
            let old_config = rt.config.clone();
            rt.config.model = model;
            (old_config, rt.config.clone())
        };
        if let Err(error) = self.persist_main_config(&new_config) {
            runtime.lock().await.config = old_config;
            return Err(error);
        }
        Ok(())
    }

    /// 子 agent 的模型切换：有运行时改内存配置并落库（失败回滚）；休眠成员
    ///（runtime 已销毁）直接写库，唤醒时按库里那份配置重建运行时
    async fn set_sub_model(&self, agent_id: &str, model: String) -> Result<(), String> {
        let entry = self
            .sub_agents
            .get(agent_id)
            .map(|entry| entry.value().clone())
            .ok_or_else(|| format!("agent {agent_id} 不存在"))?;
        let runtime = entry.lock().await.runtime.clone();
        match runtime {
            // 锁纪律（同 set_source_enabled）：rt 锁只包住「读旧值 + 写新值」，
            // 落库在锁外——持久层 IO 不占运行时锁，失败再取锁回滚
            Some(runtime) => {
                let (old_config, new_config) = {
                    let mut rt = runtime.lock().await;
                    let old_config = rt.config.clone();
                    rt.config.model = model;
                    (old_config, rt.config.clone())
                };
                if let Err(error) = self.persist_agent_config(agent_id, &new_config) {
                    runtime.lock().await.config = old_config;
                    return Err(error);
                }
                Ok(())
            }
            // 休眠：库里那份配置就是它的全部状态，写进去即等于换了模型
            None => {
                let Some(db) = self.deps.db.as_ref() else {
                    return Err(format!("agent {agent_id} 已休眠，且无持久层可写入模型"));
                };
                let mut config = crate::repo::agent_repo::get_config(db, agent_id)
                    .ok_or_else(|| format!("agent {agent_id} 缺少登记配置"))?;
                config.model = model;
                crate::repo::agent_repo::set_config(db, agent_id, &config)
            }
        }
    }

    // ─── 会话级档位 ─────────────────────────────

    /// 会话级思考档位（变更入流，重启后保持）
    pub async fn set_thinking(&self, thinking: Option<String>) -> Result<(), String> {
        let _lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能切换思考档位".to_string())?;
        let runtime = self.runtime();
        let (old_config, new_config) = {
            let mut rt = runtime.lock().await;
            let old_config = rt.config.clone();
            rt.config.thinking = thinking;
            (old_config, rt.config.clone())
        };
        if let Err(error) = self.persist_main_config(&new_config) {
            runtime.lock().await.config = old_config;
            return Err(error);
        }
        Ok(())
    }

    // ─── 可选来源开关 ──────────────────────────

    /// 启用或禁用当前 Agent 的可选来源。配置立即写入 Runtime 与 agents 表，
    /// 但本 Step 已冻结的 ToolSet 不变，下一个 Step 重新解析。
    pub async fn set_source_enabled(
        &self,
        agent_id: &str,
        source_id: &str,
        enabled: bool,
    ) -> Result<(), String> {
        let _lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能调整来源".to_string())?;
        let runtime = if agent_id == MAIN_AGENT_ID {
            self.runtime()
        } else {
            let entry = self
                .sub_agents
                .get(agent_id)
                .map(|entry| entry.value().clone())
                .ok_or_else(|| format!("agent {agent_id} 不存在"))?;
            entry
                .lock()
                .await
                .runtime
                .clone()
                .ok_or_else(|| format!("agent {agent_id} 当前没有运行时"))?
        };

        if crate::agent::tools::is_core_source(source_id) {
            return Err(format!("来源 {source_id} 是核心能力，不能禁用"));
        }

        // 锁纪律（同 agent_snapshot / clear_conversation）：rt 锁内只取快照，
        // cm 锁单独拿——压缩在 cm 锁内跨网络 await（最长 120s），嵌套持 rt 锁
        // 等 cm 会把 deliver / abort / 通知注入一起拖住
        let (role, old_config, context_manager) = {
            let rt = runtime.lock().await;
            let role = match rt.kind {
                AgentKind::Main => ToolRole::Main,
                AgentKind::Sub => ToolRole::SubAgent,
            };
            (role, rt.config.clone(), rt.context_manager.clone())
        };
        let mut new_config = old_config.clone();
        new_config
            .enabled_sources
            .retain(|current| current != source_id);
        if enabled {
            new_config.enabled_sources.push(source_id.to_string());
        }
        // 两份 schema 预算一把 cm 锁内取齐：policy_for 只读配置，这里不假设
        // enabled_sources 与预算无关，新旧各算一次
        let (old_budget, new_budget) = {
            let cm = context_manager.lock().await;
            (
                cm.policy_for(&old_config).tool_schema_budget,
                cm.policy_for(&new_config).tool_schema_budget,
            )
        };

        // surface 解析与校验都在锁外
        let current_surface = crate::agent::tools::AgentToolSet::resolve(
            &self.deps.tools,
            role,
            &old_config.allowed_tools,
            &old_config.enabled_sources,
            old_budget,
        );
        if !current_surface
            .discoverable_source_ids()
            .contains(source_id)
        {
            return Err(format!(
                "来源 {source_id} 对当前 Agent 不可见，或已被工具白名单排除"
            ));
        }
        if !enabled && !old_config.allowed_tools.is_empty() {
            return Err(format!(
                "来源 {source_id} 由 allowed_tools 显式启用；调整工具白名单后才会移除"
            ));
        }

        let next_surface = crate::agent::tools::AgentToolSet::resolve(
            &self.deps.tools,
            role,
            &new_config.allowed_tools,
            &new_config.enabled_sources,
            new_budget,
        );
        if enabled
            && next_surface
                .deferred_source_ids()
                .iter()
                .any(|id| id == source_id)
        {
            return Err(format!(
                "启用来源 {source_id} 会超过工具 schema 预算；请先禁用其他可选来源"
            ));
        }

        // 重取 rt 锁提交：期间配置被并发改动（set_model / set_thinking 等）
        // 就放弃本次而不是覆盖，调用方带新状态重算
        let mut rt = runtime.lock().await;
        if rt.config != old_config {
            return Err("配置已并发变更，请重试".to_string());
        }
        self.persist_agent_config(agent_id, &new_config)?;
        rt.config = new_config;
        Ok(())
    }

    // ─── 落库 ───────────────────────────────────

    fn persist_main_config(&self, config: &AgentConfig) -> Result<(), String> {
        let Some(db) = self.deps.db.as_ref() else {
            return Ok(());
        };
        crate::repo::agent_repo::set_config(db, &main_agent_key(&self.id), config)
    }

    fn persist_agent_config(&self, agent_id: &str, config: &AgentConfig) -> Result<(), String> {
        let Some(db) = self.deps.db.as_ref() else {
            return Ok(());
        };
        let key = if agent_id == MAIN_AGENT_ID {
            main_agent_key(&self.id)
        } else {
            agent_id.to_string()
        };
        crate::repo::agent_repo::set_config(db, &key, config)
    }

    // ─── 配置派生 ───────────────────────────────

    /// 从配置派生文件夹归属：全局助手不归文件夹（None），
    /// 其余取规范化后的 working_dir（空串视为无归属）。
    ///
    /// 这是本条规则唯一的推导处，且只在两个时刻用：建行时（repo/session_repo/recovery.rs
    /// 的 materialize）与装载时行缺失的兜底。写进 sessions.folder 之后那一行就是权威，
    /// 内存里的 Session.folder 是它的副本；配置后来改了 working_dir 也不回填——
    /// 改 working_dir 不算改会话归属。
    pub(crate) fn derive_folder(config: &AgentConfig) -> Option<String> {
        if config.is_global {
            return None;
        }
        let ws = config.working_dir.to_string_lossy().into_owned();
        if ws.is_empty() { None } else { Some(ws) }
    }
}

#[cfg(test)]
mod tests {
    use wem_protocol::settings::main_agent_key;
    use wem_protocol::wire::agent::config::AgentConfig;

    use crate::agent::sessions::registry::{SessionRegistry, SessionRegistryConfig};

    #[tokio::test]
    async fn source_set_enabled_updates_the_next_tool_surface() {
        let mgr = SessionRegistry::new();
        crate::agent::tools::test_support::install_optional_source(
            &mgr.tool_registry(),
            "demo",
            "mcp__demo__probe",
        );
        let id = mgr.create_session(AgentConfig::default()).unwrap();
        let session = mgr.get_session(&id).unwrap();

        session
            .set_source_enabled("main", "mcp:demo", true)
            .await
            .unwrap();
        let snapshot = session.context_snapshot("main").await.unwrap();
        let tool_names = snapshot
            .entries
            .iter()
            .filter_map(|entry| match entry {
                wem_protocol::wire::agent::context::ContextEntry::ToolSet(tool_set) => Some(
                    tool_set
                        .tools
                        .iter()
                        .map(|tool| tool.name.as_str())
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            })
            .flatten()
            .collect::<Vec<_>>();
        assert!(tool_names.contains(&"mcp__demo__probe"), "{tool_names:?}");

        session
            .set_source_enabled("main", "mcp:demo", false)
            .await
            .unwrap();
        let runtime = mgr.get_session(&id).unwrap().runtime();
        assert!(
            !runtime
                .lock()
                .await
                .config
                .enabled_sources
                .contains(&"mcp:demo".to_string())
        );
    }

    #[tokio::test]
    async fn source_set_enabled_rejects_core_and_schema_overflow() {
        let mgr = SessionRegistry::new();
        crate::agent::tools::test_support::install_optional_source(
            &mgr.tool_registry(),
            "demo",
            "mcp__demo__probe",
        );
        let policy = wem_protocol::settings::ContextPolicy {
            tool_schema_budget: 1,
            ..Default::default()
        };
        let id = mgr
            .create_session(AgentConfig {
                context_policy: Some(policy),
                ..Default::default()
            })
            .unwrap();
        let session = mgr.get_session(&id).unwrap();

        let core = session
            .set_source_enabled("main", "builtin:filesystem", false)
            .await
            .unwrap_err();
        assert!(core.contains("核心能力"));

        let overflow = session
            .set_source_enabled("main", "mcp:demo", true)
            .await
            .unwrap_err();
        assert!(overflow.contains("schema 预算"));
    }

    #[tokio::test]
    async fn config_update_changes_agent_state_without_writing_dialogue_log() {
        let db = crate::repo::init_memory_db();
        let mgr = SessionRegistry::with_db(
            db.clone(),
            SessionRegistryConfig::default(),
            wem_provider::ModelRegistry::empty(),
            crate::agent::tools::ToolRegistry::new(),
            crate::agent::hooks::HookEngine::new(Vec::new()),
        );
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        mgr.set_session_thinking(&id, Some("high".into()))
            .await
            .unwrap();

        let session = mgr.get_session(&id).unwrap();
        assert!(
            session
                .agent_message_log()
                .effective_messages()
                .unwrap()
                .is_empty()
        );
        let config = crate::repo::agent_repo::get_config(&db, &main_agent_key(&id)).unwrap();
        assert_eq!(config.thinking.as_deref(), Some("high"));
    }
}
