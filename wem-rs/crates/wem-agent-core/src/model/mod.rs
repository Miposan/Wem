//! Model — 端点声明、路由与窗口、按 wire 造实例、发现可用模型
//!
//! 判据：改窗口预算只动这里；加一个厂商只动声明的数据（endpoint）

pub mod discovery;
pub mod endpoint;
pub mod factory;
pub mod registry;

pub use endpoint::{ModelInfo, ProviderInfo, WireApi, normalize_model};
pub use factory::{ProviderFactory, WireFactory, build_provider};
pub use registry::ModelRegistry;
