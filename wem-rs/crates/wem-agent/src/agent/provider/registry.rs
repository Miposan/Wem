//! ModelRegistry — 模型路由表
//!
//! 从各 ProviderInfo 构建 `model_name → ProviderConfig` 路由。每个 Turn 开始时
//! 取一份配置模板，写入本次模型和会话级生成参数，再构造该 Turn 的 Provider。

use std::collections::HashMap;
use std::sync::Arc;

use super::{Provider, ProviderConfig, build_provider};
use wem_protocol::agent::config::AgentConfig;
use wem_protocol::agent::provider::{ProviderInfo, normalize_model};

/// 一个已注册模型对应的端点配置模板
#[derive(Clone)]
pub struct ModelEntry {
    config: ProviderConfig,
    #[cfg(test)]
    provider: Option<Arc<dyn Provider>>,
    pub info: ProviderInfo,
    model: String,
}

#[derive(Clone)]
pub struct ModelRegistry {
    /// 规范化模型名 → 端点配置
    entries: HashMap<String, ModelEntry>,
    default_model: String,
    /// 第一个成功注册的模型；默认模型未命中时稳定回退到它
    fallback_key: Option<String>,
}

impl ModelRegistry {
    /// 空路由表（测试、未配置运行时的构造基座）
    pub fn empty() -> Self {
        Self {
            entries: HashMap::new(),
            default_model: String::new(),
            fallback_key: None,
        }
    }

    /// 从多个端点配置构建路由表。
    /// 每个 ProviderInfo 的模型映射到同一份 ProviderConfig 模板；模型名按 API
    /// 使用的规范名去重；同名模型来自多个端点时拒绝构建，避免静默覆盖。
    pub fn from_providers(
        providers: Vec<(ProviderConfig, ProviderInfo)>,
        default_model: String,
    ) -> Result<Self, String> {
        let mut entries: HashMap<String, ModelEntry> = HashMap::new();
        let mut fallback_key = None;
        for (config, info) in providers {
            for m in &info.models {
                let model = m.id().to_string();
                let key = normalize_model(&model);
                if let Some(existing) = entries.get(&key) {
                    return Err(format!(
                        "模型 '{key}' 重复注册：provider '{}' 的 '{}' 与 provider '{}' 的 '{}' 冲突",
                        existing.info.id, existing.model, info.id, model
                    ));
                }
                fallback_key.get_or_insert_with(|| key.clone());
                entries.insert(
                    key,
                    ModelEntry {
                        config: config.clone(),
                        #[cfg(test)]
                        provider: None,
                        info: info.clone(),
                        model,
                    },
                );
            }
        }
        Ok(Self {
            entries,
            default_model,
            fallback_key,
        })
    }

    /// 按模型名找到端点；未注册返回 None。空模型名回退默认模型。
    pub fn resolve(&self, model: &str) -> Option<&ModelEntry> {
        if model.is_empty() {
            return self.resolve_default();
        }
        self.entries.get(&normalize_model(model))
    }

    /// 为一个 Turn 构造 Provider。模型、温度和思考档位在这里一次性写入
    /// ProviderConfig；该 Provider 随这个 Turn 的生命周期存在。
    pub fn resolve_route(
        &self,
        model: &str,
        agent: &AgentConfig,
    ) -> Result<(String, Arc<dyn Provider>), String> {
        let requested = if model.is_empty() {
            self.default_model.as_str()
        } else {
            model
        };
        let entry = self
            .resolve(model)
            .ok_or_else(|| format!("模型 '{requested}' 未注册（无对应 provider 端点）"))?;
        let config = entry.config.clone().for_turn(
            entry.model.clone(),
            agent.temperature,
            agent.thinking.as_deref(),
        );
        #[cfg(test)]
        if let Some(provider) = &entry.provider {
            return Ok((entry.model.clone(), provider.clone()));
        }
        Ok((entry.model.clone(), build_provider(config)))
    }

    #[cfg(test)]
    pub(crate) fn from_test_provider(
        provider: Arc<dyn Provider>,
        info: ProviderInfo,
        default_model: String,
    ) -> Self {
        let mut entries = HashMap::new();
        let mut fallback_key = None;
        for model in &info.models {
            let model = model.id().to_string();
            let key = normalize_model(&model);
            fallback_key.get_or_insert_with(|| key.clone());
            entries.insert(
                key,
                ModelEntry {
                    config: ProviderConfig::default(),
                    provider: Some(provider.clone()),
                    info: info.clone(),
                    model,
                },
            );
        }
        Self {
            entries,
            default_model,
            fallback_key,
        }
    }

    /// 回退链：default_model 命中 → 否则第一个注册模型（顺序稳定）
    fn resolve_default(&self) -> Option<&ModelEntry> {
        self.entries
            .get(&normalize_model(&self.default_model))
            .or_else(|| {
                self.fallback_key
                    .as_ref()
                    .and_then(|key| self.entries.get(key))
            })
    }

    /// 默认模型的路由条目；registry 为空时返回 None。
    pub fn default_entry(&self) -> Option<&ModelEntry> {
        self.resolve_default()
    }

    pub fn default_model(&self) -> &str {
        &self.default_model
    }

    /// 按 agent 配置解析实际使用的模型名与声明窗口：配置为空串即默认模型。
    /// 「空串落默认」这一判据只此一家——runtime 出生、快照恢复、Turn 路由
    /// 共用，不许各自再写一遍 if is_empty
    pub fn resolve_window<'a>(&'a self, config_model: &'a str) -> (&'a str, Option<u32>) {
        let model = if config_model.is_empty() {
            self.default_model()
        } else {
            config_model
        };
        (model, self.context_budget(model))
    }

    /// 全部可路由模型名（/model 命令列出）
    pub fn list_models(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .entries
            .values()
            .map(|entry| entry.model.clone())
            .collect();
        names.sort();
        names
    }

    /// 模型声明的上下文窗口（配置里没写返回 None，调用方用全局默认）。
    pub fn context_budget(&self, model: &str) -> Option<u32> {
        let name = normalize_model(model);
        self.entries.get(&name)?.info.models.iter().find_map(|m| {
            (normalize_model(m.id()) == name)
                .then(|| m.context_budget())
                .flatten()
        })
    }

    /// 端点数量（reload 摘要用；按 provider id 去重）
    pub fn provider_count(&self) -> usize {
        self.entries
            .values()
            .map(|e| e.info.id.as_str())
            .collect::<std::collections::HashSet<_>>()
            .len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wem_protocol::agent::provider::ModelInfo;

    fn config() -> ProviderConfig {
        ProviderConfig::default()
    }

    fn info(id: &str, models: Vec<ModelInfo>) -> ProviderInfo {
        let mut info = ProviderInfo::blank(id);
        info.models = models;
        info
    }

    fn registry_error(result: Result<ModelRegistry, String>) -> String {
        match result {
            Ok(_) => panic!("expected registry error"),
            Err(error) => error,
        }
    }

    #[test]
    fn rejects_duplicate_models_across_providers() {
        let error = registry_error(ModelRegistry::from_providers(
            vec![
                (
                    config(),
                    info("official", vec![ModelInfo::Id("deepseek-v4".into())]),
                ),
                (
                    config(),
                    info("gateway", vec![ModelInfo::Id("deepseek-v4[1M]".into())]),
                ),
            ],
            "deepseek-v4".into(),
        ));

        assert!(error.contains("deepseek-v4"));
        assert!(error.contains("official"));
        assert!(error.contains("gateway"));
    }

    #[test]
    fn missing_default_uses_first_registered_model() {
        let registry = ModelRegistry::from_providers(
            vec![(
                config(),
                info(
                    "test",
                    vec![
                        ModelInfo::Id("first".into()),
                        ModelInfo::Id("second".into()),
                    ],
                ),
            )],
            "missing".into(),
        )
        .expect("registry");

        assert_eq!(
            registry.default_entry().map(|entry| entry.model.as_str()),
            Some("first")
        );
    }

    #[test]
    fn normalized_name_finds_model_and_context_budget() {
        let registry = ModelRegistry::from_providers(
            vec![(
                config(),
                info(
                    "test",
                    vec![ModelInfo::Detailed {
                        id: "deepseek-v4[1M]".into(),
                        vision: false,
                        ctx: Some(1_000_000),
                    }],
                ),
            )],
            "deepseek-v4".into(),
        )
        .expect("registry");
        let agent = AgentConfig {
            model: "deepseek-v4".into(),
            ..AgentConfig::default()
        };

        let (model, _) = registry
            .resolve_route("deepseek-v4", &agent)
            .expect("route");
        assert_eq!(model, "deepseek-v4[1M]");
        assert_eq!(registry.context_budget("deepseek-v4"), Some(1_000_000));
    }
}
