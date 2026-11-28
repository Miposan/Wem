//! 知识库变更通知的参数。
//!
//! 只带「哪个工作空间里的哪一篇」，不带操作：树不大，界面收到就重新拉这一篇
//!（为什么不带操作，见 wire/rpc.rs 里 DOCUMENT_CHANGED 的注释）。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// document.changed 与 document.deleted 的参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DocumentChangeNotification {
    pub workspace: String,
    pub doc_id: String,
}
