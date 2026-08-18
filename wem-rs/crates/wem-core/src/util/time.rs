//! 时间 — ISO 8601 当前时间字符串（毫秒精度，UTC）

/// 生成当前时间的 ISO 8601 字符串（毫秒精度）
pub fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
