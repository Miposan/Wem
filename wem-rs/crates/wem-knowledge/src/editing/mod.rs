//! 改一棵块树：在树上做的四个操作，和每种块类型的规则。
//!
//! 操作只改内存里的树，不碰文件也不碰索引。做完过一遍规则，不合规就把树恢复成
//! 操作之前的样子，失败不留半成品。

mod ops;
mod rules;

pub use ops::{OpError, delete, insert, move_node, update};
pub use rules::{RuleError, check, check_subtree};
