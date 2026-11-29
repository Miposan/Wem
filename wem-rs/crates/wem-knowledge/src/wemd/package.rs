//! 包本身：一篇文档的文件表示。
//!
//! 格式（清单、正文、资源条目、认不出的条目）的读写在 wem-doc：读进来是什么，写回去还是
//! 什么。这一层只做两件事：文件表示和知识库的块树之间换算，以及核对资源的内容哈希——
//! 哈希要用 sha2，wem-doc 不替谁算。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use wem_doc::{Document, ParseError, Unrecognized, WriteError};

use super::assets::{Asset, AssetId};
use super::body::{self, BodyError};
use crate::tree::DocTree;

/// 文档包的扩展名。
pub const EXTENSION: &str = "wemd";

// ─── 错误 ────────────────────────────────────────────────────────

/// 包读不了，或者内容对不上。
#[derive(Debug, thiserror::Error)]
pub enum PackageError {
    #[error(transparent)]
    Archive(#[from] wem_doc::ArchiveError),
    #[error(transparent)]
    Body(#[from] BodyError),
    #[error("清单不是合法的 JSON: {0}")]
    BadManifest(String),
    #[error("清单不是 UTF-8 文本")]
    ManifestNotUtf8,
    #[error("正文条目 {0} 不是 UTF-8 文本")]
    TextNotUtf8(String),
    #[error("包的格式版本是 {found}，这里只认 {supported}")]
    UnsupportedFormat { found: u32, supported: u32 },
    #[error("包里没有清单")]
    MissingManifest,
    #[error("清单指明的正文条目 {0} 不在包里")]
    MissingText(String),
    #[error("资源 {entry} 的内容算出来的哈希和它的名字对不上，文件损坏了")]
    CorruptAsset { entry: String },
    #[error("{} 不是一个具体的文件路径", .0.display())]
    NotAFile(PathBuf),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

// ─── 包 ──────────────────────────────────────────────────────────

/// 一篇文档：块树，和包里内嵌的资源。资源按 ID 排，同一个内容只有一份。
///
/// 认不出的东西（清单上多出来的键、不是清单正文资源的条目）原样跟着这一份走，写回时带回。
#[derive(Debug, Clone, PartialEq)]
pub struct Package {
    pub doc: DocTree,
    pub assets: BTreeMap<AssetId, Asset>,
    unrecognized: Unrecognized,
}

impl Package {
    pub fn new(doc: DocTree) -> Self {
        Self {
            doc,
            assets: BTreeMap::new(),
            unrecognized: Unrecognized::default(),
        }
    }

    /// 放进一份资源，交回它的 ID。ID 是内容的哈希，所以同一份内容放几次都只有一条，
    /// 扩展名由先进来的那一次定。
    pub fn put_asset(&mut self, bytes: Vec<u8>, mime: Option<&str>) -> AssetId {
        let id = AssetId::of(&bytes);
        self.assets
            .entry(id)
            .or_insert_with(|| Asset::new(bytes, mime));
        id
    }

    /// 从字节读出一个包。
    pub fn read(bytes: &[u8]) -> Result<Package, PackageError> {
        Self::from_document(Document::from_bytes(bytes).map_err(read_error)?)
    }

    /// 从文件读出一个包。
    pub fn open(path: &Path) -> Result<Package, PackageError> {
        Self::from_document(Document::open(path).map_err(read_error)?)
    }

    /// 写成一个包。先校验块树，不合法的树不写。
    pub fn write(&self) -> Result<Vec<u8>, PackageError> {
        self.to_document()?.to_bytes().map_err(write_error)
    }

    /// 存成文件。先写同目录下的临时文件，写完再改名替换原文件；中途失败时原文件完好。
    pub fn save(&self, path: &Path) -> Result<(), PackageError> {
        self.to_document()?.save(path).map_err(write_error)
    }

    /// 这一篇的文件表示。写盘从这里走。
    fn to_document(&self) -> Result<Document, BodyError> {
        body::document_of(&self.doc, &self.assets, &self.unrecognized)
    }

    fn from_document(document: Document) -> Result<Package, PackageError> {
        let mut assets = BTreeMap::new();
        for (id, asset) in document.assets() {
            let id = body::asset_id(id);
            if AssetId::of(&asset.bytes) != id {
                return Err(PackageError::CorruptAsset {
                    entry: id.entry_name(&asset.extension),
                });
            }
            assets.insert(
                id,
                Asset {
                    bytes: asset.bytes.clone(),
                    extension: asset.extension.clone(),
                },
            );
        }
        Ok(Package {
            doc: body::tree_of(&document),
            assets,
            unrecognized: document.unrecognized().clone(),
        })
    }
}

// ─── 错误换算 ────────────────────────────────────────────────────
//
// wem-doc 的错和这一层的变体一一对应，加一个变体会在这里编译不过。读的人按包的错误处理，
// 不用知道底下是哪一层。

fn read_error(error: ParseError) -> PackageError {
    match error {
        ParseError::Archive(error) => PackageError::Archive(error),
        ParseError::Body(error) => PackageError::Body(body::read_error(error)),
        ParseError::MissingManifest => PackageError::MissingManifest,
        ParseError::ManifestNotUtf8 => PackageError::ManifestNotUtf8,
        ParseError::BadManifest(reason) => PackageError::BadManifest(reason),
        ParseError::UnsupportedFormat { found, supported } => {
            PackageError::UnsupportedFormat { found, supported }
        }
        ParseError::MissingText(name) => PackageError::MissingText(name),
        ParseError::TextNotUtf8(name) => PackageError::TextNotUtf8(name),
        ParseError::Io(error) => PackageError::Io(error),
    }
}

fn write_error(error: WriteError) -> PackageError {
    match error {
        WriteError::Archive(error) => PackageError::Archive(error),
        WriteError::NotAFile(path) => PackageError::NotAFile(path),
        WriteError::Io(error) => PackageError::Io(error),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};

    use zip::write::SimpleFileOptions;

    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00";

    /// 一个正常的清单。
    const MANIFEST: &[u8] = br#"{"format":1,"text":"doc.json"}"#;

    /// 手打一个包：条目按给的顺序写进去。测试里要造出别的工具写进来的东西。
    fn pack(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, bytes) in entries {
            zip.start_file(*name, SimpleFileOptions::default())
                .expect("条目写进内存");
            zip.write_all(bytes).expect("条目写进内存");
        }
        zip.finish().expect("打包到内存不会失败").into_inner()
    }

    /// 清单正常、正文是给的这段文本的包。
    fn normal(text: &str, extra: &[(&str, &[u8])]) -> Vec<u8> {
        let mut entries = vec![("manifest.json", MANIFEST), ("doc.json", text.as_bytes())];
        entries.extend_from_slice(extra);
        pack(&entries)
    }

    /// 包里的条目，按顺序：名字和内容。
    fn entries(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
        let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).expect("包读得回来");
        (0..archive.len())
            .map(|index| {
                let mut file = archive.by_index(index).expect("条目读得出来");
                let mut content = Vec::new();
                std::io::copy(&mut file, &mut content).expect("条目读得出来");
                (file.name().to_string(), content)
            })
            .collect()
    }

    /// 一篇带两个块和一个资源的包
    fn sample(asset: AssetId) -> Package {
        let text = format!(
            "{{\"id\":\"d1\",\"type\":\"doc\",\"title\":\"笔记\",\"children\":[\n  {{\"id\":\"p1\",\"type\":\"paragraph\",\"content\":\"一段话\"}},\n  {{\"id\":\"a1\",\"type\":\"image\",\"ref\":\"{}\"}}\n]}}\n",
            asset.hex()
        );
        let mut package = Package::new(body::parse(&text).unwrap());
        package.assets.insert(asset, Asset::new(PNG.to_vec(), None));
        package
    }

    #[test]
    fn a_package_round_trips_byte_for_byte() {
        let package = sample(AssetId::of(PNG));
        let bytes = package.write().unwrap();
        let read_back = Package::read(&bytes).unwrap();
        assert_eq!(read_back, package);
        assert_eq!(
            read_back.write().unwrap(),
            bytes,
            "读出来再写回去，字节不变"
        );
    }

    #[test]
    fn what_we_cannot_read_is_carried_along() {
        let asset = AssetId::of(PNG);
        let asset_name = asset.entry_name("png");
        let text = format!(
            "{{\"id\":\"d1\",\"type\":\"doc\",\"title\":\"\",\"children\":[\n  {{\"id\":\"a1\",\"type\":\"image\",\"ref\":\"{}\"}}\n]}}\n",
            asset.hex()
        );
        let bytes = pack(&[
            (
                "manifest.json",
                br#"{"format":1,"text":"doc.json","x-tool":"kanban 0.3"}"#.as_slice(),
            ),
            ("doc.json", text.as_bytes()),
            (asset_name.as_str(), PNG),
            ("notes/readme.txt", b"hello".as_slice()),
            // assets/ 下不是资源名的条目不是资源，照样留着
            ("assets/readme.txt", b"x".as_slice()),
        ]);

        let package = Package::read(&bytes).expect("认不出的东西不该让包读不出来");
        assert_eq!(package.assets.len(), 1, "按名字认得出的只有一份资源");

        let written = entries(&package.write().unwrap());
        let names: Vec<&str> = written.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "manifest.json",
                "doc.json",
                asset_name.as_str(),
                "notes/readme.txt",
                "assets/readme.txt",
            ],
            "认不出的条目写回时还在"
        );
        assert_eq!(written[3].1.as_slice(), b"hello");
        assert_eq!(written[4].1.as_slice(), b"x");
        assert_eq!(
            written[0].1.as_slice(),
            br#"{"format":1,"text":"doc.json","x-tool":"kanban 0.3"}"#,
            "清单上多出来的键写回时还在"
        );
        assert_eq!(
            Package::read(&package.write().unwrap()).unwrap(),
            package,
            "写回再读，认不出的部分还在"
        );
    }

    #[test]
    fn asset_content_is_checked_against_its_name() {
        let asset = AssetId::of(PNG);
        let text = body::canonical(&sample(asset).doc).unwrap();
        let broken = normal(
            &text,
            &[(asset.entry_name("png").as_str(), b"not the picture")],
        );
        assert!(matches!(
            Package::read(&broken),
            Err(PackageError::CorruptAsset { .. })
        ));
    }

    #[test]
    fn the_same_bytes_are_stored_once() {
        let mut package = Package::new(body::parse("{\"id\":\"d1\",\"type\":\"doc\"}").unwrap());
        let first = package.put_asset(PNG.to_vec(), None);
        assert_eq!(package.assets.len(), 1);
        assert_eq!(
            package.assets[&first].extension, "png",
            "没有 MIME 就从内容认"
        );
        let again = package.put_asset(PNG.to_vec(), Some("image/x-png"));
        assert_eq!(again, first);
        assert_eq!(package.assets.len(), 1, "同一份内容只有一条");
        package.put_asset(b"other".to_vec(), None);
        assert_eq!(package.assets.len(), 2);
    }

    #[test]
    fn broken_packages_name_what_is_wrong() {
        let doc = body::canonical(&sample(AssetId::of(PNG)).doc).unwrap();

        let newer = pack(&[
            (
                "manifest.json",
                br#"{"format":2,"text":"doc.json"}"#.as_slice(),
            ),
            ("doc.json", doc.as_bytes()),
        ]);
        assert!(matches!(
            Package::read(&newer),
            Err(PackageError::UnsupportedFormat {
                found: 2,
                supported: 1
            })
        ));

        assert!(matches!(
            Package::read(&pack(&[("doc.json", doc.as_bytes())])),
            Err(PackageError::MissingManifest)
        ));

        let pointing = pack(&[
            (
                "manifest.json",
                br#"{"format":1,"text":"body.json"}"#.as_slice(),
            ),
            ("doc.json", doc.as_bytes()),
        ]);
        assert!(matches!(
            Package::read(&pointing),
            Err(PackageError::MissingText(name)) if name == "body.json"
        ));

        let garbage = pack(&[
            ("manifest.json", b"not json".as_slice()),
            ("doc.json", doc.as_bytes()),
        ]);
        assert!(matches!(
            Package::read(&garbage),
            Err(PackageError::BadManifest(_))
        ));

        let empty_type = pack(&[
            ("manifest.json", MANIFEST),
            (
                "doc.json",
                br#"{"id":"d1","type":"doc","children":[{"id":"p1","type":""}]}"#.as_slice(),
            ),
        ]);
        assert!(matches!(
            Package::read(&empty_type),
            Err(PackageError::Body(BodyError::EmptyType { .. }))
        ));
    }

    #[test]
    fn save_replaces_the_file_whole_and_leaves_no_temp_file() {
        let package = sample(AssetId::of(PNG));
        // 目录要活到测试结束：随作用域删掉
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("笔记.wemd");
        package.save(&path).unwrap();
        package.save(&path).unwrap();
        assert_eq!(Package::open(&path).unwrap(), package);
        let left: Vec<std::ffi::OsString> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(
            left,
            vec![std::ffi::OsString::from("笔记.wemd")],
            "目录里只有这一个文件"
        );
    }

    #[test]
    fn the_tree_is_validated_before_anything_is_written() {
        let mut package = sample(AssetId::of(PNG));
        let again = package.doc.children[0].clone();
        package.doc.children.push(again);
        assert!(matches!(
            package.write(),
            Err(PackageError::Body(BodyError::DuplicateId { .. }))
        ));
    }
}
