//! 图片块物化 — 三条 wire 投影共用（读文件、超限缩放、base64、缓存）

use crate::vocabulary::content::ContentBlock;

/// Image 块物化结果：(MIME 类型, base64 数据)。三协议投影各取所需：
/// - Chat：data URL 内嵌 → {"type":"image_url","image_url":{"url":"data:{mime};base64,{data}"}}
/// - Responses：input_image → {"type":"input_image","image_url":"data:{mime};base64,{data}"}
/// - Anthropic：base64 source → {"type":"image","source":{"type":"base64","media_type":{mime},"data":{data}}}
///
/// 内部模型只存路径（见 content 模块头注释「多模态规矩」），物化发生在投影时。
/// mime 是 String 而非 'static：超限缩放后重编码为 PNG，mime 动态
pub(super) struct ImageData {
    pub mime: String,
    pub base64: std::sync::Arc<String>,
}

impl ImageData {
    /// data URL 形态（Chat 与 Responses 共用；Anthropic 用 source 三字段，不走这里）
    pub(super) fn data_url(&self) -> String {
        format!("data:{};base64,{}", self.mime, self.base64)
    }
}

/// 图片物化缓存：(路径, mtime) → (mime, base64)。历史里的图每轮请求全量重发，
/// 不缓存则每轮重复磁盘 IO + MB 级编码（daemon 多客户端共享 runtime，是停顿源）。
/// mtime 进键防文件被替换后读到旧缓存；条目上限 64，超限全清（防内存无界）。
type ImageCache = std::sync::Mutex<
    std::collections::HashMap<(String, std::time::SystemTime), (String, std::sync::Arc<String>)>,
>;
static IMAGE_CACHE: std::sync::OnceLock<ImageCache> = std::sync::OnceLock::new();

/// 载荷上限（base64 后超 Anthropic 5MB 会被拒；原始字节 ×4/3 膨胀，
/// 3.75MB 原始 ≈ 5MB base64）
const MAX_IMAGE_BYTES: u64 = 3_932_160; // 3.75 MB
/// 长边上限（Anthropic 推荐 1568px；超过视觉收益递减且载荷膨胀）
const MAX_IMAGE_DIM: u32 = 1568;

/// 超限图片缩放重编码：长边压到 1568px、输出 PNG。解码失败返回 None
///（个别奇特格式退回原数据交给端点报错，不静默吞图）
fn downscale_to_png(raw: &[u8]) -> Option<(String, Vec<u8>)> {
    let img = image::load_from_memory(raw).ok()?;
    let (w, h) = (img.width(), img.height());
    let img = if w.max(h) > MAX_IMAGE_DIM {
        let ratio = MAX_IMAGE_DIM as f32 / w.max(h) as f32;
        img.resize(
            ((w as f32 * ratio) as u32).max(1),
            ((h as f32 * ratio) as u32).max(1),
            image::imageops::FilterType::Lanczos3,
        )
    } else {
        img
    };
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, image::ImageFormat::Png).ok()?;
    Some(("image/png".to_string(), out.into_inner()))
}

/// 读图片文件并 base64 编码（带缓存）。超限（字节数超载荷）先缩放重编码为
/// PNG——多模态投影的统一防线：用户贴大图不再报错让模型自救。失败（文件被
/// 删/移动/扩展名变了）返回错误文案，调用方降级成 text 块，不静默丢图。
pub(super) fn read_image_data(path: &str) -> Result<ImageData, String> {
    let ext_mime = ContentBlock::image_media_type(path)
        .ok_or_else(|| "not a recognized image extension".to_string())?;
    use base64::Engine as _;

    // 读 + 超限缩放（mime 随缩放结果变）
    let load = || -> Result<(String, Vec<u8>), String> {
        let raw = std::fs::read(path).map_err(|e| format!("{e}"))?;
        if raw.len() as u64 > MAX_IMAGE_BYTES
            && let Some((mime, png)) = downscale_to_png(&raw)
        {
            return Ok((mime, png));
        }
        Ok((ext_mime.to_string(), raw))
    };

    let cache = IMAGE_CACHE.get_or_init(Default::default);
    // mtime 可得才走缓存（平台不支持 mtime 时直接读）
    if let Ok(meta) = std::fs::metadata(path)
        && let Ok(mtime) = meta.modified()
    {
        let key = (path.to_string(), mtime);
        if let Ok(c) = cache.lock()
            && let Some((mime, b64)) = c.get(&key)
        {
            return Ok(ImageData {
                mime: mime.clone(),
                base64: b64.clone(),
            });
        }
        let (mime, bytes) = load()?;
        let encoded = std::sync::Arc::new(base64::engine::general_purpose::STANDARD.encode(bytes));
        if let Ok(mut c) = cache.lock() {
            if c.len() >= 64 {
                c.clear();
            }
            c.insert(key, (mime.clone(), encoded.clone()));
        }
        return Ok(ImageData {
            mime,
            base64: encoded,
        });
    }
    let (mime, bytes) = load()?;
    Ok(ImageData {
        mime,
        base64: std::sync::Arc::new(base64::engine::general_purpose::STANDARD.encode(bytes)),
    })
}

/// 图片物化失败的降级文案（各协议自行包进自己的 text 块形状）
pub(super) fn image_unavailable_text(path: &str, err: &str) -> String {
    format!("[image unavailable: {path} ({err})]")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_image_data_missing_file_is_error() {
        // 缺文件返回 Err（调用方降级 text 块），不 panic
        assert!(read_image_data("definitely/missing/img.png").is_err());
    }

    #[test]
    fn image_data_url_format() {
        let img = ImageData {
            mime: "image/png".to_string(),
            base64: std::sync::Arc::new("QUJD".to_string()),
        };
        assert_eq!(img.data_url(), "data:image/png;base64,QUJD");
    }
}
