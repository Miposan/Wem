//! provider 的单元测试共用的辅助函数。只在测试时编译，正式构建里没有这个模块。

/// 一张 1×1 的 png。投影函数吃真实文件路径，所以测试必须把它落盘。
const ONE_PIXEL_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

/// 在独占的临时目录里写一张 1×1 png，返回目录与图片路径。
///
/// 调用方必须把目录绑到变量上并活到测试结尾，否则图片会在投影读取之前被删掉。
/// 用独占目录而不是固定文件名：并行跑测试时固定名字会互相覆盖，还留下永不清理的垃圾。
pub(crate) fn write_test_png(name: &str) -> (tempfile::TempDir, String) {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(ONE_PIXEL_PNG)
        // 常量是编译期固定的合法 base64，解码只可能成功
        .expect("ONE_PIXEL_PNG 不是合法 base64");
    let dir = tempfile::tempdir().expect("系统临时目录不可用，投影测试无法落盘");
    let path = dir.path().join(name);
    std::fs::write(&path, bytes).expect("临时目录不可写，投影测试无法落盘");
    let shown = path.to_string_lossy().into_owned();
    (dir, shown)
}
