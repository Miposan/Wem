//! DTO — daemon HTTP 统一响应格式。
//!
//! `ApiResponse` 是 HTTP 适配层的响应包装（code/msg/data），属 daemon 不属 core
//!（core 是纯逻辑，无 HTTP 概念）。原在 wem-core/dto，随「HTTP 层归属」修正迁入。

use serde::Serialize;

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
