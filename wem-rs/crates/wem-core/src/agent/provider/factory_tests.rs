//! factory 的测试（配置合流规则）
//!
//! 从实现文件尾部拆出（规矩：测试独立 _tests.rs，实现文件保持可读性）。

use super::*;
use wem_protocol::provider::ModelInfo;

fn settings() -> crate::config::AgentSettings {
    crate::config::AgentSettings::default()
}

fn deepseek_like() -> ProviderInfo {
    ProviderInfo {
        id: "deepseek".into(),
        name: "DeepSeek".into(),
        base_url: "https://api.deepseek.com".into(),
        wire: WireApi::Responses,
        api_key: None,
        env_key: Some("DEEPSEEK_API_KEY".into()),
        thinking_field: None,
        reasoning_effort: None,
        thinking_enabled: None,
        thinking_budget: None,
        max_tokens: None,
        temperature: None,
        http_headers: Default::default(),
        env_http_headers: Default::default(),
        models: vec![ModelInfo::Id("deepseek-v4-flash".into())],
    }
}

#[test]
fn empty_providers_is_config_error() {
    // 无内置表：providers 空 → 报错（端点定义必须在 wem.json）
    assert!(resolve_infos(&settings()).is_err());
    let mut cfg = settings();
    cfg.providers = vec![deepseek_like()];
    assert_eq!(resolve_infos(&cfg).unwrap().len(), 1);
}

#[test]
fn local_headers_win_over_global() {
    // 同名 header：局域优先，全局只补缺（两级配置原则）
    let mut cfg = settings();
    cfg.custom_headers.insert("X-Sign".into(), "global".into());
    cfg.custom_headers.insert("X-Extra".into(), "yes".into());
    let mut info = deepseek_like();
    info.http_headers.insert("X-Sign".into(), "local".into());

    let headers = merge_headers(&cfg, &info);
    assert_eq!(headers.get("X-Sign").map(String::as_str), Some("local"));
    assert_eq!(headers.get("X-Extra").map(String::as_str), Some("yes"));
}

#[test]
fn options_local_overrides_global() {
    let mut cfg = settings();
    cfg.reasoning_effort = Some("high".into());
    cfg.thinking_budget = Some(2048);
    let mut info = deepseek_like();
    info.reasoning_effort = Some("max".into());

    let o = merge_options(&cfg, &info);
    // 局域有值 → 局域赢
    assert_eq!(o.reasoning_effort.as_deref(), Some("max"));
    // 局域 None → 全局兜底
    assert_eq!(o.thinking_budget, Some(2048));
}
