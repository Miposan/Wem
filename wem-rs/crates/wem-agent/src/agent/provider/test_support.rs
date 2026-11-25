//! provider 的单元测试共用的辅助函数。只在测试时编译，正式构建里没有这个模块。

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
