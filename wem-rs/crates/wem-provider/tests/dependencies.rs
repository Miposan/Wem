//! 依赖清单的硬约定：provider 既不认识接口层，也不认识内核。
//!
//! provider 是基础设施层，只和 HTTP 打交道，输入词汇是自己的（端点的协议族、模型
//! 条目、内容块与角色）。依赖 wem-protocol 就等于让自己的形状跟着协议走，协议为界面
//! 改一个字段，这一层跟着编译不过；依赖 wem-agent 则是基础设施反过来认识上层。
//! 两侧共用的形状各留一份，由 daemon 投影。

/// 读 Cargo.toml 原文，只看代码部分（# 之后的注释不算）。
#[test]
fn provider_depends_on_neither_the_wire_crate_nor_the_kernel() {
    let manifest = include_str!("../Cargo.toml");
    let offenders: Vec<&str> = manifest
        .lines()
        .map(|line| line.split('#').next().unwrap_or_default())
        .filter(|code| code.contains("wem-protocol") || code.contains("wem-agent"))
        .collect();
    assert!(
        offenders.is_empty(),
        "接口对象与内核都不许住进 provider：crates/wem-provider 的依赖清单里出现了 {offenders:?}——\
         供应商只在这层打交道，两侧共用的形状在接口层，内核的形状在 wem-agent，中间由 daemon 投影"
    );
}
