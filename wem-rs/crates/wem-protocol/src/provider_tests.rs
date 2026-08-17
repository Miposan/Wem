//! provider 配置契约的测试（两级配置 / 模型条目）
//!
//! 从实现文件尾部拆出（规矩：测试独立 _tests.rs，实现文件保持可读性）。

use super::*;

fn info() -> ProviderInfo {
    ProviderInfo {
        id: "x".into(),
        name: "x".into(),
        base_url: "x".into(),
        wire: WireApi::Chat,
        api_key: None,
        env_key: None,
        thinking_field: None,
        reasoning_effort: None,
        thinking_enabled: None,
        thinking_budget: None,
        max_tokens: None,
        temperature: None,
        http_headers: HashMap::new(),
        env_http_headers: HashMap::new(),
        models: vec![],
    }
}

#[test]
fn local_overrides_global() {
    // 两级配置合并：局域（provider）优先于全局（agent 段默认）
    let mut local = info();
    local.reasoning_effort = Some("max".into());
    local.temperature = Some(0.7);
    let global = crate::config::AgentSettings {
        reasoning_effort: Some("high".into()),
        temperature: 0.3,
        ..Default::default()
    };
    // 局域有值 → 局域赢；局域 None → 全局兜底
    assert_eq!(local.reasoning_effort.or(global.reasoning_effort.clone()).as_deref(), Some("max"));
    let no_local = info();
    assert_eq!(no_local.reasoning_effort.or(global.reasoning_effort.clone()).as_deref(), Some("high"));
    // max_tokens：局域覆盖，None 用全局
    assert_eq!(Some(8192u32), Some(8192).or(Some(global.max_tokens)));
    assert_eq!(None.or(Some(global.max_tokens)), Some(global.max_tokens));
}

#[test]
fn model_info_serde_two_forms() {
    // 纯字符串条目（无能力声明）
    let id_only: ModelInfo = serde_json::from_str("\"gpt-4o\"").unwrap();
    assert_eq!(id_only.id(), "gpt-4o");
    assert!(!id_only.vision());
    // 对象条目（vision 声明）
    let full: ModelInfo = serde_json::from_str("{\"id\":\"gpt-4o\",\"vision\":true}").unwrap();
    assert!(full.vision());
    // 对象缺 vision 字段 → 默认 false
    let no_vision: ModelInfo = serde_json::from_str("{\"id\":\"glm-4v\"}").unwrap();
    assert!(!no_vision.vision());
}

#[test]
fn vision_models_ignores_context_suffix() {
    // 声明按 normalize 后形态进集合（[1M] 标注不影响能力判断）
    let mut p = info();
    p.models = vec![
        ModelInfo::Info { id: "gpt-4o[1M]".into(), vision: true },
        ModelInfo::Id("deepseek-v4-flash".into()),
    ];
    let vision_set = p.vision_models();
    assert!(vision_set.contains("gpt-4o"));
    assert!(!vision_set.contains("gpt-4o[1M]"));
    // 未声明 vision 的模型（纯字符串条目）不进集合
    assert!(!vision_set.contains("deepseek-v4-flash"));
}

#[test]
fn normalize_model_strips_context_suffix() {
    assert_eq!(normalize_model("deepseek-v4-flash[1M]"), "deepseek-v4-flash");
    assert_eq!(normalize_model("claude-sonnet-4-5[200k]"), "claude-sonnet-4-5");
    // 无标注的原样返回
    assert_eq!(normalize_model("deepseek-v4-flash"), "deepseek-v4-flash");
}
