//! ModelRegistry — 模型注册与选择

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
