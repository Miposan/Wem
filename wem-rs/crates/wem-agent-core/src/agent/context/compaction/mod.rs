//! compaction — 压缩：超线之后怎么缩。
//!
//! unit 定边界（工作单元、压缩线与热区）；masking 是机械折叠（不调模型）；
//! decide 判「要不要压、怎么压」（阈值只在那里用）；compact 是 LLM 摘要与落账；
//! background 把摘要挪到执行之外跑、Step 边界应用；status 是「跑没跑」标记。
//! transform 是循环面前的唯一出口（触发、压不动通知、超窗恢复都经它）。

pub(super) mod background;
pub(super) mod compact;
pub(super) mod decide;
pub(super) mod masking;
mod status;
pub(super) mod transform;
pub(super) mod unit;

pub use compact::SummaryRequest;
pub use status::CompactStatus;
