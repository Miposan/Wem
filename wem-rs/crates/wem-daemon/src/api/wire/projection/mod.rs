//! 投影：内核词汇与线上词汇互译，三个方向各一个文件。
//!
//! 两边各有一份定义：内核那套记事实（wem-agent 的 LedgerMessage + wem-provider
//! 的内容块，wem-knowledge 的块树与工作空间结果），线上这套给界面（wem-protocol 的
//! Message、块树与工作空间结果）。名字一致是刻意的——界面看到的样子不因内核怎么存
//! 而变；定义的独立也是刻意的——一边改形状，另一边在这里编译不过。
//!
//! - outbound — 内核对象 → 线上对象：应答与快照
//! - inbound — 线上对象 → 内核对象：请求的参数
//! - events — 内核事件 → 通知帧，外加知识库变更的全连接广播
//!
//! 写法：逐字段解构（不带 ..）、逐块逐档穷尽 match（不写 _）。内核给消息加一个
//! 部件、给内容块加一种变体、给种类加一档，这里先红，而不是悄悄漏一段事实。
//! 收在一处、不抽 trait：今天只有 WebSocket 一个消费方，抽了是预付结构。

pub(crate) mod events;
pub(crate) mod inbound;
pub(crate) mod outbound;
