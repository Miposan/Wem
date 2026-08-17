//! provider 共享类型的测试（normalize_model / 图片物化）
//!
//! 从实现文件尾部拆出（规矩：测试独立 _tests.rs，实现文件保持可读性）。

use super::*;

#[test]
fn read_image_data_missing_file_is_error() {
    // 缺文件返回 Err（调用方降级 text 块），不 panic
    assert!(read_image_data("definitely/missing/img.png").is_err());
}

#[test]
fn image_data_url_format() {
    let img = ImageData { mime: "image/png", base64: std::sync::Arc::new("QUJD".to_string()) };
    assert_eq!(img.data_url(), "data:image/png;base64,QUJD");
}
