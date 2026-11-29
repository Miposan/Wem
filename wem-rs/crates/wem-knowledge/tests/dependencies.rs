//! 依赖清单的硬约定：知识库不认识接口层。
//!
//! wem-protocol 住着两端共用的形状。知识库的领域模型（块树、块、块的属性、操作参数）
//! 是它自己的：拿协议当依赖，就等于让领域模型跟着界面走——协议为了界面改一个字段，
//! 知识库跟着编译不过。所以两边各有一份，换算在 daemon 的接口层。

/// 读 Cargo.toml 原文，只看代码部分（# 之后的注释不算）。
#[test]
fn knowledge_does_not_depend_on_the_wire_crate() {
    let manifest = include_str!("../Cargo.toml");
    let offenders: Vec<&str> = manifest
        .lines()
        .map(|line| line.split('#').next().unwrap_or_default())
        .filter(|code| code.contains("wem-protocol"))
        .collect();
    assert!(
        offenders.is_empty(),
        "接口对象不许住进知识库：crates/wem-knowledge 的依赖清单里出现了 wem-protocol（{offenders:?}）——\
         知识库要什么形状，在自己这一侧定义，daemon 负责换算"
    );
}
