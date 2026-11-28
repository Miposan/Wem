//! 包本身：清单、正文和资源合在一起，能从字节读出来，也能写成字节、存成文件。
//!
//! 读一个包：取清单，按清单取正文，正文解析成块树，资源逐个核对内容哈希。
//! 认不出的条目跳过，清单和它指明的正文必须在。
//! 写一个包：先校验块树，按规范形式排条目，清单在前，正文其后，资源按 ID 排。

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::archive::{self, ArchiveError, Entry};
use super::assets::{self, Asset, AssetId};
use super::body::{BodyError, canonical, parse};
use super::manifest::{FORMAT, MANIFEST_ENTRY, Manifest};
use wem_protocol::wire::knowledge::DocTree;

/// 文档包的扩展名。
pub const EXTENSION: &str = "wemd";

// ─── 错误 ────────────────────────────────────────────────────────

/// 包读不了，或者内容对不上。
#[derive(Debug, thiserror::Error)]
pub enum PackageError {
    #[error(transparent)]
    Archive(#[from] ArchiveError),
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
    #[error("资源目录下的 {0} 不是资源的名字")]
    BadAssetEntry(String),
    #[error("资源 {entry} 的内容算出来的哈希和它的名字对不上，文件损坏了")]
    CorruptAsset { entry: String },
    #[error("{} 不是一个具体的文件路径", .0.display())]
    NotAFile(PathBuf),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

// ─── 包 ──────────────────────────────────────────────────────────

/// 一篇文档：块树，和包里内嵌的资源。资源按 ID 排，同一个内容只有一份。
#[derive(Debug, Clone, PartialEq)]
pub struct Package {
    pub doc: DocTree,
    pub assets: BTreeMap<AssetId, Asset>,
}

impl Package {
    pub fn new(doc: DocTree) -> Self {
        Self {
            doc,
            assets: BTreeMap::new(),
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
        let entries = archive::read(bytes)?;
        let manifest = entry(&entries, MANIFEST_ENTRY)
            .ok_or(PackageError::MissingManifest)
            .and_then(|bytes| text_of(bytes, PackageError::ManifestNotUtf8))
            .and_then(|text| {
                serde_json::from_str::<Manifest>(text)
                    .map_err(|e| PackageError::BadManifest(e.to_string()))
            })?;
        if manifest.format != FORMAT {
            return Err(PackageError::UnsupportedFormat {
                found: manifest.format,
                supported: FORMAT,
            });
        }
        let text = entry(&entries, &manifest.text)
            .ok_or_else(|| PackageError::MissingText(manifest.text.clone()))
            .and_then(|bytes| text_of(bytes, PackageError::TextNotUtf8(manifest.text.clone())))?;
        let doc = parse(text)?;

        let mut assets = BTreeMap::new();
        for entry in &entries {
            let Some(name) = entry.name.strip_prefix(assets::DIR) else {
                continue;
            };
            let (id, extension) = assets::parse_entry_name(name)
                .ok_or_else(|| PackageError::BadAssetEntry(entry.name.clone()))?;
            if AssetId::of(&entry.bytes) != id {
                return Err(PackageError::CorruptAsset {
                    entry: entry.name.clone(),
                });
            }
            assets.insert(
                id,
                Asset {
                    bytes: entry.bytes.clone(),
                    extension,
                },
            );
        }
        Ok(Package { doc, assets })
    }

    /// 写成一个包。先校验块树，不合法的树不写。
    pub fn write(&self) -> Result<Vec<u8>, PackageError> {
        let manifest = Manifest::current();
        let mut entries = vec![
            Entry {
                name: MANIFEST_ENTRY.to_string(),
                bytes: manifest.to_canonical().into_bytes(),
                compressed: true,
            },
            Entry {
                name: manifest.text,
                bytes: canonical(&self.doc)?.into_bytes(),
                compressed: true,
            },
        ];
        entries.extend(self.assets.iter().map(|(id, asset)| Entry {
            name: id.entry_name(&asset.extension),
            bytes: asset.bytes.clone(),
            compressed: false,
        }));
        Ok(archive::write(&entries)?)
    }

    /// 从文件读出一个包。
    pub fn open(path: &Path) -> Result<Package, PackageError> {
        Self::read(&std::fs::read(path)?)
    }

    /// 存成文件。先写同目录下的临时文件，写完再改名替换原文件；
    /// 中途失败时原文件完好，临时文件删掉。
    pub fn save(&self, path: &Path) -> Result<(), PackageError> {
        let name = path
            .file_name()
            .ok_or_else(|| PackageError::NotAFile(path.to_path_buf()))?;
        let mut temp_name = OsString::from(".");
        temp_name.push(name);
        temp_name.push(".tmp");
        let temp = path.with_file_name(temp_name);
        let bytes = self.write()?;
        let saved = std::fs::write(&temp, &bytes).and_then(|_| std::fs::rename(&temp, path));
        if saved.is_err() {
            // 清理失败没有别的补救办法，原文件也没被碰过
            let _ = std::fs::remove_file(&temp);
        }
        saved.map_err(PackageError::Io)
    }
}

fn entry<'a>(entries: &'a [Entry], name: &str) -> Option<&'a [u8]> {
    entries
        .iter()
        .find(|entry| entry.name == name)
        .map(|entry| entry.bytes.as_slice())
}

fn text_of(bytes: &[u8], error: PackageError) -> Result<&str, PackageError> {
    std::str::from_utf8(bytes).map_err(|_| error)
}

#[cfg(test)]
mod tests {
    use super::super::manifest::TEXT_ENTRY;
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00";

    /// 一篇带两个块和一个资源的包
    fn sample(asset: AssetId) -> Package {
        let text = format!(
            "{{\"id\":\"d1\",\"type\":\"doc\",\"title\":\"笔记\",\"children\":[\n  {{\"id\":\"p1\",\"type\":\"paragraph\",\"content\":\"一段话\"}},\n  {{\"id\":\"a1\",\"type\":\"image\",\"ref\":\"{}\"}}\n]}}\n",
            asset.hex()
        );
        let mut package = Package::new(parse(&text).unwrap());
        package.assets.insert(asset, Asset::new(PNG.to_vec(), None));
        package
    }

    fn manifest_entry() -> Entry {
        Entry {
            name: MANIFEST_ENTRY.to_string(),
            bytes: Manifest::current().to_canonical().into_bytes(),
            compressed: true,
        }
    }

    fn text_entry(doc: &DocTree) -> Entry {
        Entry {
            name: TEXT_ENTRY.to_string(),
            bytes: canonical(doc).unwrap().into_bytes(),
            compressed: true,
        }
    }

    #[test]
    fn a_package_round_trips_byte_for_byte() {
        let asset = AssetId::of(PNG);
        let package = sample(asset);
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
    fn entries_are_ordered_and_only_text_is_compressed() {
        let asset = AssetId::of(PNG);
        let entries = archive::read(&sample(asset).write().unwrap()).unwrap();
        let asset_name = format!("assets/{}.png", asset.hex());
        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, vec![MANIFEST_ENTRY, TEXT_ENTRY, asset_name.as_str()]);
        let compressed: Vec<bool> = entries.iter().map(|entry| entry.compressed).collect();
        assert_eq!(compressed, vec![true, true, false]);
        assert_eq!(
            entries[0].bytes.as_slice(),
            &b"{\"format\":1,\"text\":\"doc.json\"}"[..],
            "清单是规范形式的一行"
        );
    }

    #[test]
    fn unknown_entries_are_skipped() {
        let asset = AssetId::of(PNG);
        let package = sample(asset);
        let base = archive::read(&package.write().unwrap()).unwrap();
        let entries = vec![
            base[0].clone(),
            base[1].clone(),
            Entry {
                name: "notes/readme.txt".to_string(),
                bytes: b"hello".to_vec(),
                compressed: true,
            },
            base[2].clone(),
        ];
        assert_eq!(
            Package::read(&archive::write(&entries).unwrap()).unwrap(),
            package,
            "认不出的条目跳过，内容不丢"
        );
    }

    #[test]
    fn asset_content_is_checked_against_its_name() {
        let asset = AssetId::of(PNG);
        let entries = vec![
            manifest_entry(),
            text_entry(&sample(asset).doc),
            Entry {
                name: asset.entry_name("png"),
                bytes: b"not the picture".to_vec(),
                compressed: false,
            },
        ];
        let bytes = archive::write(&entries).unwrap();
        assert!(matches!(
            Package::read(&bytes),
            Err(PackageError::CorruptAsset { .. })
        ));
    }

    #[test]
    fn the_same_bytes_are_stored_once() {
        let mut package = Package::new(parse("{\"id\":\"d1\",\"type\":\"doc\"}").unwrap());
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
        let asset = AssetId::of(PNG);
        let doc = sample(asset).doc;
        let pack = |entries: Vec<Entry>| archive::write(&entries).unwrap();

        let newer = Entry {
            name: MANIFEST_ENTRY.to_string(),
            bytes: br#"{"format":2,"text":"doc.json"}"#.to_vec(),
            compressed: true,
        };
        assert!(matches!(
            Package::read(&pack(vec![newer, text_entry(&doc)])),
            Err(PackageError::UnsupportedFormat {
                found: 2,
                supported: 1
            })
        ));
        assert!(matches!(
            Package::read(&pack(vec![text_entry(&doc)])),
            Err(PackageError::MissingManifest)
        ));
        let pointing = Entry {
            name: MANIFEST_ENTRY.to_string(),
            bytes: br#"{"format":1,"text":"body.json"}"#.to_vec(),
            compressed: true,
        };
        assert!(matches!(
            Package::read(&pack(vec![pointing, text_entry(&doc)])),
            Err(PackageError::MissingText(name)) if name == "body.json"
        ));
        let odd = Entry {
            name: "assets/readme.txt".to_string(),
            bytes: b"x".to_vec(),
            compressed: false,
        };
        assert!(matches!(
            Package::read(&pack(vec![manifest_entry(), text_entry(&doc), odd])),
            Err(PackageError::BadAssetEntry(name)) if name == "assets/readme.txt"
        ));
    }

    #[test]
    fn save_replaces_the_file_whole_and_leaves_no_temp_file() {
        let asset = AssetId::of(PNG);
        let package = sample(asset);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("笔记.wemd");
        package.save(&path).unwrap();
        package.save(&path).unwrap();
        assert_eq!(Package::open(&path).unwrap(), package);
        let left: Vec<OsString> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(
            left,
            vec![OsString::from("笔记.wemd")],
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
