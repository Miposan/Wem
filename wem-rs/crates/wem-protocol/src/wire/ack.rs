//! 一次性回执：做完了，没有别的东西要交回。
//!
//! 说出来只是一句「好了」，但它是出线的事实：客户端拿到的 result 就是这一个
//! 键。二十来个方法（session.send、session.abort、sessions.set_model、
//! documents.delete、workspaces.close …）回的都是它，写在各自的处理函数里
//! 等于同一件事说二十遍。

use serde::{Deserialize, Serialize};

/// 只表示「做完了」的回执。
///
/// ok=false 只出现在「无事可做也算正常结束」的地方（会话本来就不在内存里、
/// 已经卸载过一次）：调用方对两种取值走同一条路。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ack {
    pub ok: bool,
}

impl Ack {
    /// 做完了的那一种。绝大多数方法只有这一个结果
    pub const DONE: Ack = Ack { ok: true };
}

/// 退订的回执：cancelled 说明这条连接上原来确实有那个订阅被停掉
///（false = 本来就没订阅，停一次也算成功）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnsubscribeAck {
    pub ok: bool,
    pub cancelled: bool,
}
