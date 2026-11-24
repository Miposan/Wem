//! 文档包的 zip 外壳：条目的读写，打包结果逐字节可重现。
//!
//! 这里只管条目。给一组条目，写出一个包；给一个包，读出一组条目。
//! 哪个条目是清单、哪个是正文、哪些是资源，由包那一层判断，这一层不认识它们。
//!
//! 规范形式：时间戳固定为 1980 年 1 月 1 日（zip 能表示的最早时间），权限固定，
//! 不写附加字段，文件名用 UTF-8。同一组条目，打出来的字节完全相同。
//! 压缩后的字节可能随压缩库的版本变化，所以逐字节一致只在同一个版本的工具之间成立；
//! 解包之后条目的内容，在任何版本下都一致。

use std::io::{Cursor, Read, Write};

use zip::result::ZipError;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipArchive, ZipWriter};

// ─── 条目 ────────────────────────────────────────────────────────

/// 包里的一个条目：名字和内容。compressed 决定它用不用压缩。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub bytes: Vec<u8>,
    pub compressed: bool,
}

// ─── 错误 ────────────────────────────────────────────────────────

/// 压缩包读写失败。
#[derive(Debug, thiserror::Error)]
pub enum ArchiveError {
    #[error("压缩包读写失败: {0}")]
    Zip(#[from] ZipError),
    #[error("读写压缩包时出错: {0}")]
    Io(#[from] std::io::Error),
}

// ─── 写 ──────────────────────────────────────────────────────────

/// 把一组条目写成一个包。条目给的顺序就是它们在包里的顺序。
pub(super) fn write(entries: &[Entry]) -> Result<Vec<u8>, ArchiveError> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for entry in entries {
        let method = if entry.compressed {
            CompressionMethod::Deflated
        } else {
            CompressionMethod::Stored
        };
        let options = SimpleFileOptions::default()
            .compression_method(method)
            .last_modified_time(DateTime::default_for_write())
            .unix_permissions(0o644);
        zip.start_file(&entry.name, options)?;
        zip.write_all(&entry.bytes)?;
    }
    Ok(zip.finish()?.into_inner())
}

// ─── 读 ──────────────────────────────────────────────────────────

/// 把一个包读成一组条目，顺序和包里一致。目录条目跳过。
///
/// 包的目录在文件末尾。文件被截断时找不到目录，整包报错，不会读出半个条目当成完整的。
pub(super) fn read(bytes: &[u8]) -> Result<Vec<Entry>, ArchiveError> {
    let mut archive = ZipArchive::new(Cursor::new(bytes))?;
    let mut entries = Vec::with_capacity(archive.len());
    for index in 0..archive.len() {
        let mut file = archive.by_index(index)?;
        if file.is_dir() {
            continue;
        }
        let mut buffer = Vec::with_capacity(file.size() as usize);
        file.read_to_end(&mut buffer)?;
        entries.push(Entry {
            name: file.name().to_string(),
            bytes: buffer,
            compressed: file.compression() != CompressionMethod::Stored,
        });
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries() -> Vec<Entry> {
        vec![
            Entry {
                name: "manifest.json".to_string(),
                bytes: br#"{"format":1,"text":"doc.json"}"#.to_vec(),
                compressed: true,
            },
            Entry {
                name: "doc.json".to_string(),
                bytes: "{\"id\":\"d1\",\"type\":\"doc\"}\n".as_bytes().to_vec(),
                compressed: true,
            },
            Entry {
                name: "assets/00.png".to_string(),
                bytes: vec![0x89, 0x50, 0x4e, 0x47],
                compressed: false,
            },
        ]
    }

    #[test]
    fn the_same_entries_pack_into_the_same_bytes() {
        let first = write(&entries()).unwrap();
        let second = write(&entries()).unwrap();
        assert_eq!(first, second, "同样的条目应打出同样的包");
        assert!(first.starts_with(&[0x50, 0x4b]), "结果是一个 zip");
    }

    #[test]
    fn read_returns_the_entries_in_order() {
        let read_back = read(&write(&entries()).unwrap()).unwrap();
        assert_eq!(read_back, entries());
    }

    #[test]
    fn methods_and_timestamps_are_what_the_canonical_form_says() {
        let bytes = write(&entries()).unwrap();
        let mut archive = ZipArchive::new(Cursor::new(bytes.as_slice())).unwrap();
        // 条目的句柄借着包，取完值就放开，再取下一个
        let text = {
            let file = archive.by_name("doc.json").unwrap();
            (file.compression(), file.last_modified())
        };
        assert_eq!(
            text,
            (
                CompressionMethod::Deflated,
                Some(DateTime::default_for_write())
            )
        );
        let asset = archive.by_name("assets/00.png").unwrap().compression();
        assert_eq!(asset, CompressionMethod::Stored);
    }

    #[test]
    fn a_truncated_package_is_reported_not_misread() {
        let bytes = write(&entries()).unwrap();
        let cut = &bytes[..bytes.len() / 2];
        assert!(
            matches!(read(cut), Err(ArchiveError::Zip(_))),
            "截断的包应报错"
        );
    }

    #[test]
    fn directory_entries_are_skipped() {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        zip.add_directory("assets/", SimpleFileOptions::default())
            .unwrap();
        zip.start_file("doc.json", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"x").unwrap();
        let bytes = zip.finish().unwrap().into_inner();
        let names: Vec<String> = read(&bytes)
            .unwrap()
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        assert_eq!(names, vec!["doc.json".to_string()]);
    }
}
