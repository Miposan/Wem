//! ModelRegistry — 多模型注册与选择
//!
//! 支持为不同角色（Router / Worker）配置独立的 Provider + 模型。
//! 未配置 router 时，所有角色共用 default provider（向后兼容）。

use std::sync::Arc;

use super::provider::Provider;

/// 模型角色
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModelRole {
    /// 小模型，用于输入分类（direct_answer / create_task / resume_task）
    Router,
    /// 大模型，用于任务执行
    Worker,
}

pub struct ModelRegistry {
    default_provider: Arc<dyn Provider>,
    default_model: String,
    router: Option<(Arc<dyn Provider>, String)>,
}

impl ModelRegistry {
    /// 单模型构造（向后兼容）
    pub fn single(provider: Arc<dyn Provider>, model: String) -> Self {
        Self {
            default_provider: provider,
            default_model: model,
            router: None,
        }
    }

    /// 配置 router 角色使用的 provider + model
    pub fn set_router(&mut self, provider: Arc<dyn Provider>, model: String) {
        self.router = Some((provider, model));
    }

    /// 按 role 获取 (provider, model_name)
    pub fn get(&self, role: ModelRole) -> (&Arc<dyn Provider>, &str) {
        match role {
            ModelRole::Worker => (&self.default_provider, &self.default_model),
            ModelRole::Router => self
                .router
                .as_ref()
                .map(|(p, m)| (p, m.as_str()))
                .unwrap_or((&self.default_provider, &self.default_model)),
        }
    }

    pub fn default_model(&self) -> &str {
        &self.default_model
    }
}
