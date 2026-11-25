//! read_file 的图片通道：大小闸门 + 摘要 + 图片路径，读后记指纹。

use std::path::Path;

use crate::agent::tools::{ToolContext, ToolResult};

/// 图片读取上限（宽）：请求载荷内的缩放由投影层统一兜底（超载图自动
/// 重编码 PNG，见 provider/types.rs），这里只挡手滑读巨型文件
const MAX_IMAGE_BYTES: u64 = 52_428_800; // 50 MB

/// 读图片文件：大小闸门 + 摘要文字 + 图片路径（投影层组装成 Image 块
/// 发给多模态模型；超载荷图在投影时缩放）。
/// 读出内容同样记入 file_tracker——图片与文本走同一守卫协议：不记指纹的话
/// 「先 read_file 再写」对图片永远无法满足（读了不 touch，写入永远被拒）
pub(super) async fn read_image(ctx: &ToolContext, path: &Path) -> ToolResult {
    let meta = match tokio::fs::metadata(path).await {
        Ok(m) => m,
        Err(e) => {
            return ToolResult::soft_error(format!("Failed to read {}: {}", path.display(), e));
        }
    };
    if meta.len() > MAX_IMAGE_BYTES {
        return ToolResult::soft_error(format!(
            "{} is {:.1} MB, too large for an image input (50 MB limit)",
            path.display(),
            meta.len() as f64 / 1024.0 / 1024.0
        ));
    }
    let bytes = match tokio::fs::read(path).await {
        Ok(b) => b,
        Err(e) => {
            return ToolResult::soft_error(format!("Failed to read {}: {}", path.display(), e));
        }
    };
    ctx.resources.file_tracker.touch(
        &ctx.ident.agent_id,
        path,
        &ctx.env.working_dir,
        bytes.len() as u64,
        crate::agent::tools::file_tracker::content_hash(&bytes),
    );
    ToolResult::ok_with_images(
        format!(
            "(image: {}, {:.1} KB)",
            path.display(),
            bytes.len() as f64 / 1024.0
        ),
        vec![path.to_string_lossy().into_owned()],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn read_image_small_ok_and_large_passes_to_projection() {
        let ctx = crate::agent::tools::test_support::test_ctx(&std::env::temp_dir());
        // 小图：摘要文字 + 图片路径
        let path = std::env::temp_dir().join("wem_test_read_img.png");
        std::fs::write(&path, b"fake-png-bytes").unwrap();
        let r = read_image(&ctx, &path).await;
        assert!(!r.is_error());
        assert!(r.content.contains("(image:"));
        assert_eq!(r.images, vec![path.to_string_lossy().into_owned()]);
        // 读图片同样记指纹：守卫的「先读后写」对图片文件也成立
        let bytes = std::fs::read(&path).unwrap();
        assert!(
            ctx.resources
                .file_tracker
                .verify(
                    "main",
                    &path,
                    &ctx.env.working_dir,
                    bytes.len() as u64,
                    crate::agent::tools::file_tracker::content_hash(&bytes)
                )
                .is_ok(),
            "读图片后应能通过编辑守卫"
        );

        // 4MB 级的大图：不再在读取层报错——超载荷的缩放由投影层兜底
        //（provider/types.rs 的 read_image_data）
        let big = std::env::temp_dir().join("wem_test_read_big.png");
        std::fs::write(&big, vec![0u8; 4 * 1024 * 1024]).unwrap();
        let r = read_image(&ctx, &big).await;
        assert!(!r.is_error(), "{}", r.content);
        assert_eq!(r.images.len(), 1);
        std::fs::remove_file(&big).ok();
    }
}
