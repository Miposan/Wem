//! 后端选择策略 — 配置声明与运行时现实合成唯一决策
//!
//! selection 是 status 与 transcribe 的共享真相：两个入口走同一个
//! 函数拿后端，「设置显示就绪」与「转写可用」由结构保证一致。
//! 规则：配置内选择（default > 本地 > 第一项，见 AudioConfig::active）
//! 优先；无任何配置时，本地模型文件在位则隐式本地兜底——「本地是
//! 出厂默认」的完整语义：模型放好，开箱即用。

use wem_protocol::agent::audio::{AudioBackend, AudioConfig, AudioProvider};

use super::local;

/// 选中当前生效的转写后端（owned：隐式兜底需要凭空构造）
pub(crate) fn select(cfg: &AudioConfig) -> Option<AudioProvider> {
    if let Some(p) = cfg.active() {
        return Some(p.clone());
    }
    implicit_local(cfg)
}

/// 隐式本地 provider：约定模型名的文件在位时构造
fn implicit_local(cfg: &AudioConfig) -> Option<AudioProvider> {
    let model = cfg.local_model_name().to_string();
    if !local::is_model_ready(&model) {
        return None;
    }
    Some(AudioProvider {
        id: "local".to_string(),
        name: None,
        wire: AudioBackend::Local,
        base_url: String::new(),
        api_key: None,
        env_key: None,
        model,
    })
}
