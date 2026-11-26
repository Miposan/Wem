//! compaction — 压缩：超线之后怎么缩。
//!
//! unit 定边界（工作单元、压缩线与热区）；masking 是机械折叠（不调模型）；
//! compact 是 LLM 摘要与落账；background 把摘要挪到执行之外跑、Step 边界应用。

pub(super) mod background;
pub(super) mod compact;
pub(super) mod masking;
pub(super) mod unit;
