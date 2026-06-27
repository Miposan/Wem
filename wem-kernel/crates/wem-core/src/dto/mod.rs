//! DTO — 统一响应格式。
//!
//! 老的 knowledge request/response（REST CRUD 契约）已随 daemon knowledge 暴露层删除。
//! knowledge 子系统未来走 Loro 同步网关，不再需要 REST CRUD 契约。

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
