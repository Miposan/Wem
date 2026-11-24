//! 测试支持 — provider 测试共享的辅助函数（规矩：测试独立 _tests.rs，共享 helper 集中在此）

/// 写 1×1 png 到临时目录，返回路径（投影物化测试用真实文件）
pub fn write_test_png(name: &str) -> String {
    use base64::Engine as _;
    let png = base64::engine::general_purpose::STANDARD
        .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==")
        .unwrap();
    let path = std::env::temp_dir().join(name);
    std::fs::write(&path, png).unwrap();
    path.to_string_lossy().into_owned()
}
