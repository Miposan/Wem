//! ModelRegistry — 模型路由表
//!
//! 从多个 provider（端点）的模型列表构建路由表：`model_name → (provider, 端点信息)`。
//! Agent 按会话选定的模型名路由到对应端点（对标 Codex：模型选择 → 路由到 provider）。
//!
//! 注册依据：每个 provider 的 `ProviderInfo.models`（该端点可用模型）；
//! `default_model` 必须存在于某 provider 的 models 中。

use std::collections::HashMap;
use std::sync::Arc;

use super::provider::provider_info::ProviderInfo;
use super::provider::Provider;

/// 一个已注册模型对应的执行端点
#[derive(Clone)]
pub struct ModelEntry {
    pub provider: Arc<dyn Provider>,
    pub info: ProviderInfo,
}

#[derive(Clone)]
pub struct ModelRegistry {
    /// 模型名 → 执行端点
    entries: HashMap<String, ModelEntry>,
    default_model: String,
}

impl ModelRegistry {
    /// 从多个已构建的 provider（+ 端点信息）构建路由表。
    /// 每个 provider 的 `info.models` 里的模型注册到该端点。
    pub fn from_providers(
        providers: Vec<(Arc<dyn Provider>, ProviderInfo)>,
        default_model: String,
    ) -> Self {
        let mut entries = HashMap::new();
        for (provider, info) in providers {
            for m in &info.models {
                entries.insert(
                    m.clone(),
                    ModelEntry { provider: Arc::clone(&provider), info: info.clone() },
                );
            }
        }
        Self { entries, default_model }
    }

    /// 按模型名路由到端点；未注册返回 None。
    /// 空模型名（会话未指定，如 daemon/WS 创建 session 时省略 model）回退默认模型
    /// —— 恢复旧实现的"未指定则用默认模型"语义，避免路由层回归报错。
    pub fn resolve(&self, model: &str) -> Option<&ModelEntry> {
        if model.is_empty() {
            return self.resolve_default();
        }
        self.entries.get(model)
    }

    /// 回退链：default_model 命中 → 否则第一个已注册模型（配置不一致时不 panic）
    fn resolve_default(&self) -> Option<&ModelEntry> {
        self.entries
            .get(&self.default_model)
            .or_else(|| self.entries.values().next())
    }

    /// 默认模型的路由条目。仅当 registry 空（无任何已注册模型）才 panic —— 那是启动级错误。
    pub fn default(&self) -> &ModelEntry {
        self.resolve_default()
            .expect("ModelRegistry 至少有一个已注册模型")
    }

    pub fn default_model(&self) -> &str {
        &self.default_model
    }

    /// 全部可路由模型名（/model 命令列出）
    pub fn list_models(&self) -> Vec<String> {
        let mut names: Vec<String> = self.entries.keys().cloned().collect();
        names.sort();
        names
    }
}
