pub mod request;
pub mod response;

use serde::Serialize;

// ─── 统一响应格式 ───────────────────────────────────────────────

#[derive(Serialize)]
pub struct ApiResponse<T: Serialize> {
    pub code: i32,
    pub msg: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<T>,
}

impl<T: Serialize> ApiResponse<T> {
    pub fn ok(data: Option<T>) -> Self {
        Self {
            code: 0,
            msg: "ok".to_string(),
            data,
        }
    }
}

// 注：blocking 辅助（原在此）已随 HTTP 层迁至 wem-daemon。
