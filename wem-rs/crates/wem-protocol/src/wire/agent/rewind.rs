//! 对话回退点。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// 回退点对应的消息边界。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum RewindPointKind {
    UserMessage,
    AssistantMessage,
}

/// 一个可用的对话回退点。
///
/// id 由内核生成，客户端只展示 label 并把 id 原样带回。当前版本的
/// id 可以映射到线性事件序号；未来若引入树节点，id 的编码可以更换，
/// 客户端交互不需要跟着改。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct RewindPoint {
    pub id: String,
    pub kind: RewindPointKind,
    pub created_at: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_point: Option<String>,
    #[serde(default)]
    pub files: Vec<String>,
}

/// session.rewind_points 的响应。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct RewindPointsResponse {
    pub points: Vec<RewindPoint>,
}

/// session.rewind 的返回：这一次往磁盘写回了多少个文件。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RewindOutcome {
    pub restored: usize,
}

#[cfg(test)]
mod tests {
    use super::{RewindPoint, RewindPointKind};

    #[test]
    fn rewind_point_hides_storage_sequence() {
        let point = RewindPoint {
            id: "seq-12".into(),
            kind: RewindPointKind::UserMessage,
            created_at: "2026-10-30T10:30:00Z".into(),
            label: "用户：继续".into(),
            snapshot_point: None,
            files: Vec::new(),
        };
        let json = serde_json::to_string(&point).unwrap();
        assert!(json.contains("\"id\":\"seq-12\""));
        assert!(!json.contains("target_seq"), "客户端协议不暴露线性序号");
    }
}
