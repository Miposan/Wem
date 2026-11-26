//! metering — 计量：用了多少、要不要截断。
//!
//! limits 算这一步可用的预算；usage 估算占用并用 provider 真实用量校准；
//! validate 是组装出口的质检（工具结果截断与配对修复）。

pub(super) mod limits;
pub(super) mod usage;
pub(super) mod validate;
