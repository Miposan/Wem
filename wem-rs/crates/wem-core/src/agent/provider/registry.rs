//! ModelRegistry — 模型路由表
//!
//! 从多个 provider（端点）的模型列表构建路由表：model_name → (provider, 端点信息)。
//! Agent 按会话选定的模型名路由到对应端点（对标 Codex：模型选择 → 路由到 provider）。
//!
//! 注册依据：每个 provider 的 ProviderInfo.models（该端点可用模型）；
//! default_model 必须存在于某 provider 的 models 中。

use std::collections::HashMap;
use std::sync::Arc;

use super::Provider;
use wem_protocol::provider::{ProviderInfo, normalize_model};

/// 一个已注册模型对应的执行端点
#[derive(Clone)]
pub struct ModelEntry {
    pub provider: Arc<dyn Provider>,
    pub info: ProviderInfo,
    model: String,
}

#[derive(Clone)]
pub struct ModelRegistry {
    /// 规范化模型名 → 执行端点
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

    /// 从多个已构建的 provider（+ 端点信息）构建路由表。
    /// 每个 provider 的 info.models 里的模型注册到该端点。模型名按 API
    /// 使用的规范名去重；同名模型来自多个端点时拒绝构建，避免静默覆盖。
    pub fn from_providers(
        providers: Vec<(Arc<dyn Provider>, ProviderInfo)>,
        default_model: String,
    ) -> Result<Self, String> {
        let mut entries: HashMap<String, ModelEntry> = HashMap::new();
        let mut fallback_key = None;
        for (provider, info) in providers {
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
                        provider: Arc::clone(&provider),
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

    /// 按模型名路由到端点；未注册返回 None。
    /// 空模型名（会话未指定，如 daemon/WS 创建 session 时省略 model）回退默认模型
    /// —— 恢复旧实现的"未指定则用默认模型"语义，避免路由层回归报错。
    pub fn resolve(&self, model: &str) -> Option<&ModelEntry> {
        if model.is_empty() {
            return self.resolve_default();
        }
        self.entries.get(&normalize_model(model))
    }

    /// 路由解析（空名回退默认模型），返回（实际模型名, provider）。
    /// 统一错误文案；loop/手动压缩/切模型共这一处（原来三处各写一份已开始漂移）
    pub fn resolve_route(
        &self,
        model: &str,
    ) -> Result<(String, Arc<dyn crate::agent::provider::Provider>), String> {
        let requested = if model.is_empty() {
            self.default_model.as_str()
        } else {
            model
        };
        let entry = self
            .resolve(model)
            .ok_or_else(|| format!("模型 '{requested}' 未注册（无对应 provider 端点）"))?;
        Ok((entry.model.clone(), entry.provider.clone()))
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
    /// 不 panic 是刻意的：热重载可能遇到「providers 都在、但还没有一个声明模型」
    /// 的中间态（表单先存端点、后拉模型），这时重载应当照常完成并等下一次修复
    pub fn default_entry(&self) -> Option<&ModelEntry> {
        self.resolve_default()
    }

    pub fn default_model(&self) -> &str {
        &self.default_model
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
    /// 名字按 normalize 后形态匹配（[1M] 标注不影响查找）
    pub fn context_window(&self, model: &str) -> Option<u32> {
        let name = normalize_model(model);
        self.entries.get(&name)?.info.models.iter().find_map(|m| {
            (normalize_model(m.id()) == name)
                .then(|| m.context_window())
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
    use crate::agent::provider::{GenerationEventStream, ProviderError};
    use async_trait::async_trait;
    use wem_protocol::provider::{ModelInfo, ProviderInfo};

    struct DummyProvider;

    #[async_trait]
    impl Provider for DummyProvider {
        async fn stream_generation(
            &self,
            _system: &str,
            _messages: &[super::super::ContextMessage],
            _tools: &[super::super::ToolDef],
            _temperature: f32,
            _model: Option<&str>,
            _overrides: Option<&wem_protocol::provider::GenerationOptions>,
        ) -> Result<GenerationEventStream, ProviderError> {
            Err(ProviderError::Network("unused".into()))
        }

        async fn complete_generation(
            &self,
            _system: &str,
            _messages: &[super::super::ContextMessage],
            _temperature: f32,
            _model: Option<&str>,
            _overrides: Option<&wem_protocol::provider::GenerationOptions>,
        ) -> Result<String, ProviderError> {
            Err(ProviderError::Network("unused".into()))
        }
    }

    fn info(id: &str, models: Vec<ModelInfo>) -> ProviderInfo {
        let mut info = ProviderInfo::blank(id);
        info.models = models;
        info
    }

    fn provider() -> Arc<dyn Provider> {
        Arc::new(DummyProvider)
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
                    provider(),
                    info("official", vec![ModelInfo::Id("deepseek-v4".into())]),
                ),
                (
                    provider(),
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
                provider(),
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
    fn normalized_name_finds_model_and_context_window() {
        let registry = ModelRegistry::from_providers(
            vec![(
                provider(),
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

        let (model, _) = registry.resolve_route("deepseek-v4").expect("route");
        assert_eq!(model, "deepseek-v4[1M]");
        assert_eq!(registry.context_window("deepseek-v4"), Some(1_000_000));
    }
}
