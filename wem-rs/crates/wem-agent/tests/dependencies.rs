//! 依赖清单的硬约定：内核不认识接口层。
//!
//! wem-protocol 住着两端共用的形状（线上事件、快照、配置文件原样）。内核拿它当
//! 依赖，就等于让自己的类型跟着协议走——协议为了界面改一个字段，内核跟着编译不过。
//! 所以每一段词汇都是两份：内核自己一份，daemon 投影一份。

/// 读 Cargo.toml 原文，只看代码部分（# 之后的注释不算）。
#[test]
fn agent_kernel_does_not_depend_on_the_wire_crate() {
    let manifest = include_str!("../Cargo.toml");
    let offenders: Vec<&str> = manifest
        .lines()
        .map(|line| line.split('#').next().unwrap_or_default())
        .filter(|code| code.contains("wem-protocol"))
        .collect();
    assert!(
        offenders.is_empty(),
        "接口对象不许住进内核：crates/wem-agent 的依赖清单里出现了 wem-protocol（{offenders:?}）——\
         内核要用什么，在自己这一侧定义，daemon 负责投影"
    );
}
