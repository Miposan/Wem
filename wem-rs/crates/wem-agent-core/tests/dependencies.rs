//! 内核不许依赖会话与应用层：wem-agent-core 的 Cargo.toml 里出现 wem-agent 就是层反过来。
//!
//! 依赖只有一个方向：wem-agent（会话与应用层）→ wem-agent-core（领域与执行）。
//! 这条缝靠清单钉住——编译期看不见「反着引用」，只有这里会红。

#[test]
fn core_never_depends_on_the_session_layer() {
    let manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("core 的 Cargo.toml 必须可读");
    // 按依赖行判，不按裸子串：包名 wem-agent-core 本身含 "wem-agent"
    let depends_on_agent = manifest.lines().any(|line| {
        let line = line.trim();
        line.starts_with("wem-agent ") || line.starts_with("wem-agent=")
    });
    assert!(
        !depends_on_agent,
        "内核不许依赖会话与应用层：wem-agent-core 的 Cargo.toml 里出现了 wem-agent"
    );
}
