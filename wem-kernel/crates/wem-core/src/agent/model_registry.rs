//! ModelRegistry — 模型注册与选择
//!
//! 当前实现为单模型注册（一个 Provider + 一个默认模型名）。
//! 后续可扩展为多模型注册，支持按场景选择不同模型
//! （如主对话用重模型、摘要/推荐用轻模型）。

use std::sync::Arc;

use super::provider::Provider;

pub struct ModelRegistry {
    default_provider: Arc<dyn Provider>,
    default_model: String,
}

impl ModelRegistry {
    pub fn single(provider: Arc<dyn Provider>, model: String) -> Self {
        Self {
            default_provider: provider,
            default_model: model,
        }
    }

    pub fn get(&self) -> (&Arc<dyn Provider>, &str) {
        (&self.default_provider, &self.default_model)
    }

    pub fn default_model(&self) -> &str {
        &self.default_model
    }
}
