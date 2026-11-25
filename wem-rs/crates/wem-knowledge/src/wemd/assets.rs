//! 文档包里的资源：按内容哈希命名，包内只存一份。
//!
//! 资源的 ID 是内容 SHA-256 的前 128 位，写成 32 个小写十六进制字符。
//! 同一张图贴两次，两个块引用同一个 ID，包里只有一个条目。
//! 读的时候重算哈希，对不上就知道内容坏了。
//! 包里只记扩展名：放进去时从 MIME 类型来，没有 MIME 的从内容的前几个字节认；
//! 交出去时的 MIME 类型从扩展名认回来。

use sha2::{Digest, Sha256};

/// 资源在包里的目录
pub(super) const DIR: &str = "assets/";

// ─── 资源 ID ──────────────────────────────────────────────────────

/// 资源的 ID：内容 SHA-256 的前 128 位。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AssetId([u8; 16]);

impl AssetId {
    /// 算出一段内容的 ID。
    pub fn of(bytes: &[u8]) -> Self {
        let digest = Sha256::digest(bytes);
        let mut id = [0u8; 16];
        id.copy_from_slice(&digest[..16]);
        Self(id)
    }

    /// 从 32 个小写十六进制字符读回来。别的一概不认。
    pub fn from_hex(text: &str) -> Option<Self> {
        let is_hex = |byte: u8| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte);
        if text.len() != 32 || !text.bytes().all(is_hex) {
            return None;
        }
        let mut id = [0u8; 16];
        for (index, slot) in id.iter_mut().enumerate() {
            let pair = &text[index * 2..index * 2 + 2];
            // 上面已经确认每一位都是十六进制字符，解析不会失败
            *slot = u8::from_str_radix(pair, 16).expect("十六进制字符必然能解析");
        }
        Some(Self(id))
    }

    pub fn hex(&self) -> String {
        self.0.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    /// 条目名：assets/<id>.<扩展名>
    pub fn entry_name(&self, extension: &str) -> String {
        format!("{DIR}{}.{extension}", self.hex())
    }
}

/// 从条目名取出资源 ID 和扩展名。传入的名字不带 assets/ 前缀。
pub(super) fn parse_entry_name(name: &str) -> Option<(AssetId, String)> {
    let (id, extension) = name.split_once('.')?;
    if extension.is_empty() || !extension.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return None;
    }
    Some((AssetId::from_hex(id)?, extension.to_string()))
}

// ─── 资源 ────────────────────────────────────────────────────────

/// 一份资源的内容和扩展名。条目名由两者定出来。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub bytes: Vec<u8>,
    pub extension: String,
}

impl Asset {
    /// 插入资源时用。扩展名先取 MIME，取不到就从内容的前几个字节认，再取不到用 bin。
    pub fn new(bytes: Vec<u8>, mime: Option<&str>) -> Self {
        let extension = mime
            .and_then(extension_for_mime)
            .or_else(|| sniff_extension(&bytes))
            .unwrap_or("bin")
            .to_string();
        Self { bytes, extension }
    }

    /// 交出去时当什么类型。包里只记扩展名，所以类型从扩展名认回来，不另存一份；
    /// 认不出的按二进制流交。
    pub fn mime(&self) -> &'static str {
        mime_for_extension(&self.extension).unwrap_or("application/octet-stream")
    }
}

/// 常见的 MIME 类型和扩展名的对照，两头都查：放进资源时由 MIME 定扩展名，
/// 交出去时由扩展名定 MIME。所以每种扩展名只对应一种 MIME。
const MIME_EXTENSIONS: [(&str, &str); 14] = [
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/gif", "gif"),
    ("image/webp", "webp"),
    ("image/svg+xml", "svg"),
    ("image/bmp", "bmp"),
    ("audio/mpeg", "mp3"),
    ("audio/wav", "wav"),
    ("audio/ogg", "ogg"),
    ("audio/mp4", "m4a"),
    ("video/mp4", "mp4"),
    ("video/webm", "webm"),
    ("application/pdf", "pdf"),
    ("text/plain", "txt"),
];

/// 参数（分号后面那截）和大小写不影响判断。
fn extension_for_mime(mime: &str) -> Option<&'static str> {
    let essence = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    // 浏览器和操作系统给这两种类型起过别名
    let essence = match essence.as_str() {
        "audio/mp3" => "audio/mpeg",
        "audio/x-wav" => "audio/wav",
        other => other,
    };
    MIME_EXTENSIONS
        .iter()
        .find(|(known, _)| *known == essence)
        .map(|(_, extension)| *extension)
}

fn mime_for_extension(extension: &str) -> Option<&'static str> {
    MIME_EXTENSIONS
        .iter()
        .find(|(_, known)| *known == extension)
        .map(|(mime, _)| *mime)
}

/// 从内容的前几个字节认出常见格式，给没有 MIME 的资源定扩展名。
fn sniff_extension(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("png");
    }
    if bytes.starts_with(b"\xff\xd8\xff") {
        return Some("jpg");
    }
    if bytes.starts_with(b"GIF8") {
        return Some("gif");
    }
    if bytes.starts_with(b"BM") {
        return Some("bmp");
    }
    if bytes.starts_with(b"%PDF") {
        return Some("pdf");
    }
    if bytes.starts_with(b"OggS") {
        return Some("ogg");
    }
    if bytes.len() >= 12 {
        if bytes.starts_with(b"RIFF") {
            return Some(if &bytes[8..12] == b"WAVE" {
                "wav"
            } else {
                "webp"
            });
        }
        if &bytes[4..8] == b"ftyp" {
            return Some("mp4");
        }
    }
    if bytes.starts_with(b"ID3") || bytes.len() >= 2 && bytes[0] == 0xff && bytes[1] & 0xe0 == 0xe0
    {
        return Some("mp3");
    }
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(256)]);
    let head = head.trim_start().to_ascii_lowercase();
    if head.starts_with("<svg") || head.starts_with("<?xml") {
        return Some("svg");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";

    #[test]
    fn id_is_the_first_128_bits_of_sha256() {
        // SHA-256 of the empty input is e3b0c442…b855
        assert_eq!(AssetId::of(b"").hex(), "e3b0c44298fc1c149afbf4c8996fb924");
        assert_eq!(AssetId::of(PNG), AssetId::of(PNG));
        assert_ne!(AssetId::of(PNG), AssetId::of(b"other"));
    }

    #[test]
    fn hex_round_trips_and_rejects_other_shapes() {
        let id = AssetId::of(PNG);
        assert_eq!(AssetId::from_hex(&id.hex()), Some(id));
        assert_eq!(AssetId::from_hex("00"), None, "长度不对");
        assert_eq!(
            AssetId::from_hex(&id.hex().to_uppercase()),
            None,
            "只认小写"
        );
        assert_eq!(
            AssetId::from_hex(&format!("+{}", &id.hex()[1..])),
            None,
            "不认正号"
        );
    }

    #[test]
    fn entry_names_round_trip() {
        let id = AssetId::of(PNG);
        let name = id.entry_name("png");
        assert_eq!(name, format!("assets/{}.png", id.hex()));
        assert_eq!(
            parse_entry_name(&name[DIR.len()..]),
            Some((id, "png".to_string()))
        );
        assert_eq!(
            parse_entry_name("readme.txt"),
            None,
            "不是资源 ID 的名字不认"
        );
        assert_eq!(parse_entry_name(&id.hex()), None, "没有扩展名不认");
    }

    #[test]
    fn mime_parameters_and_case_are_ignored() {
        assert_eq!(extension_for_mime("image/PNG; charset=binary"), Some("png"));
        assert_eq!(extension_for_mime(" text/plain "), Some("txt"));
        assert_eq!(extension_for_mime("application/x-unknown"), None);
    }

    #[test]
    fn an_asset_is_served_as_the_mime_its_extension_came_from() {
        assert_eq!(Asset::new(PNG.to_vec(), None).mime(), "image/png");
        assert_eq!(
            Asset::new(b"hello".to_vec(), Some("text/plain")).mime(),
            "text/plain"
        );
        assert_eq!(
            Asset::new(b"hello".to_vec(), Some("application/x-unknown")).mime(),
            "application/octet-stream",
            "认不出的类型放进去时成了 bin，交出去就是二进制流"
        );
    }

    #[test]
    fn sniffing_reads_the_first_bytes() {
        assert_eq!(sniff_extension(PNG), Some("png"));
        assert_eq!(sniff_extension(b"\xff\xd8\xff\xe0"), Some("jpg"));
        assert_eq!(sniff_extension(b"RIFF\0\0\0\0WEBPVP8 "), Some("webp"));
        assert_eq!(sniff_extension(b"RIFF\0\0\0\0WAVEfmt "), Some("wav"));
        assert_eq!(sniff_extension(b"ID3\x04\x00"), Some("mp3"));
        assert_eq!(sniff_extension(b"\xff\xfb\x90\x64"), Some("mp3"));
        assert_eq!(sniff_extension(b"\0\0\0\x18ftypmp42"), Some("mp4"));
        assert_eq!(
            sniff_extension(b"  <?xml version=\"1.0\"?><svg"),
            Some("svg")
        );
        assert_eq!(sniff_extension(b"just some text"), None);
        assert_eq!(sniff_extension(b""), None);
    }

    #[test]
    fn asset_picks_extension_from_mime_then_content() {
        assert_eq!(Asset::new(PNG.to_vec(), None).extension, "png");
        assert_eq!(
            Asset::new(b"hello".to_vec(), Some("text/plain")).extension,
            "txt"
        );
        assert_eq!(
            Asset::new(b"hello".to_vec(), Some("application/x-unknown")).extension,
            "bin"
        );
    }
}
