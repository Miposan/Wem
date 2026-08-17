//! 消息模型的测试（媒体类型推断）
//!
//! 从实现文件尾部拆出（规矩：测试独立 _tests.rs，实现文件保持可读性）。

use super::ContentBlock;

#[test]
fn image_media_type_cases() {
    assert_eq!(ContentBlock::image_media_type("a/b/c.PNG"), Some("image/png")); // 大写
    assert_eq!(ContentBlock::image_media_type("photo.Jpg"), Some("image/jpeg"));
    assert_eq!(ContentBlock::image_media_type("anim.webp"), Some("image/webp"));
    assert_eq!(ContentBlock::image_media_type("doc.pdf"), None);
    assert_eq!(ContentBlock::image_media_type("noext"), None);
    // bmp 不在协议通吃清单（Anthropic 400），明确不识别
    assert_eq!(ContentBlock::image_media_type("old.bmp"), None);
}
