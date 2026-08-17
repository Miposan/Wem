//! FileOps 的测试（图片读取路径）
//!
//! 从实现文件尾部拆出（规矩：测试独立 _tests.rs，实现文件保持可读性）。

use super::*;

#[tokio::test]
async fn read_image_small_ok_and_oversize_error() {
    // 小图：摘要文字 + 图片路径
    let path = std::env::temp_dir().join("wem_test_read_img.png");
    std::fs::write(&path, b"fake-png-bytes").unwrap();
    let r = read_image(&path).await;
    assert!(!r.is_error);
    assert!(r.content.contains("(image:"));
    assert_eq!(r.images, vec![path.to_string_lossy().into_owned()]);

    // 超限（>3.75MB 原始字节，base64 后超 Anthropic 5MB 载荷限）：报错不返图
    let big = std::env::temp_dir().join("wem_test_read_big.png");
    std::fs::write(&big, vec![0u8; 4 * 1024 * 1024]).unwrap();
    let r = read_image(&big).await;
    assert!(r.is_error);
    assert!(r.content.contains("image limit"));
    std::fs::remove_file(&big).ok();
}
