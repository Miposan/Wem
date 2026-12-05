//! metering — 计量：用了多少、要不要截断。
//!
//! limits 算这一步可用的预算；estimate 按 token 估文本、工具声明与账本消息；
//! usage 估算占用并用 provider 真实用量校准。
//! 工具结果的截断与配对修复不在这里：那是工具层的事（tools/layer/pairing）

pub(super) mod estimate;
pub(super) mod limits;
pub(super) mod usage;
