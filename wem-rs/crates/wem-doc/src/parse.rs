//! 从 wemd 的字节读出一篇文档：清单、正文、资源；认不出的部分原样留在文档里。
//!
//! 读是宽容的：正文的空白、键序、认不出的键都能读，认不出的键进块的属性，写回时原样
//! 出去。结构上的错（根不是 doc、块 ID 重复或为空）直接报错——修不了的东西不能装作
//! 读懂了。

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::archive::{self, ArchiveError, Entry};
use crate::block::{Block, Blocks, ROOT_KIND};
use crate::document::{ASSET_DIR, Asset, Document, Unrecognized, asset_of_entry_name};
use crate::manifest::{FORMAT, MANIFEST_ENTRY, Manifest};

/// 读包失败。
#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    #[error(transparent)]
    Archive(#[from] ArchiveError),
    #[error("包里没有清单")]
    MissingManifest,
    #[error("清单不是 UTF-8 文本")]
    ManifestNotUtf8,
    #[error("清单读不懂: {0}")]
    BadManifest(String),
    #[error("包的格式版本是 {found}，这里只认 {supported}")]
    UnsupportedFormat { found: u32, supported: u32 },
    #[error("清单指明的正文条目 {0} 不在包里")]
    MissingText(String),
    #[error("正文条目 {0} 不是 UTF-8 文本")]
    TextNotUtf8(String),
    #[error("正文读不懂: {0}")]
    BadBody(String),
    #[error("根块没有写类型")]
    MissingRootType,
    #[error("根块的类型是 {found}，应该是 doc")]
    RootType { found: String },
    #[error("有一个块的 id 是空的")]
    EmptyId,
    #[error("块 {id} 的类型名是空的")]
    EmptyType { id: String },
    #[error("id {id} 在这篇文档里出现了两次")]
    DuplicateId { id: String },
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl Document {
    /// 从 wemd 的字节读出一篇文档。
    pub fn from_bytes(bytes: &[u8]) -> Result<Document, ParseError> {
        let entries = archive::read(bytes)?;
        let manifest_bytes = lookup(&entries, MANIFEST_ENTRY).ok_or(ParseError::MissingManifest)?;
        let manifest_text =
            std::str::from_utf8(manifest_bytes).map_err(|_| ParseError::ManifestNotUtf8)?;
        let manifest = read_manifest(manifest_text)?;
        if manifest.format != FORMAT {
            return Err(ParseError::UnsupportedFormat {
                found: manifest.format,
                supported: FORMAT,
            });
        }
        let text_entry = manifest.text.clone();
        let body_bytes = lookup(&entries, &text_entry)
            .ok_or_else(|| ParseError::MissingText(text_entry.clone()))?;
        let body = std::str::from_utf8(body_bytes)
            .map_err(|_| ParseError::TextNotUtf8(text_entry.clone()))?;

        let root = read_body(body)?;
        let mut assets = BTreeMap::new();
        let mut unknown_entries = Vec::new();
        for entry in entries {
            if entry.name == MANIFEST_ENTRY || entry.name == text_entry {
                continue;
            }
            match entry
                .name
                .strip_prefix(ASSET_DIR)
                .and_then(asset_of_entry_name)
            {
                Some((id, extension)) => {
                    assets.insert(
                        id,
                        Asset {
                            extension,
                            bytes: entry.bytes,
                        },
                    );
                }
                None => unknown_entries.push(entry),
            }
        }
        Ok(Document::new(
            root.id,
            root.title,
            root.props,
            root.children,
            assets,
            Unrecognized {
                manifest_keys: manifest.unknown,
                entries: unknown_entries,
            },
        ))
    }

    /// 从文件读出一篇文档。
    pub fn open(path: &Path) -> Result<Document, ParseError> {
        Self::from_bytes(&std::fs::read(path)?)
    }
}

/// 文件里根块的形状。根上的 title 和属性与别的块不同，所以单独一个形状。
#[derive(Deserialize)]
struct WireDoc {
    id: String,
    #[serde(default)]
    title: String,
    #[serde(flatten)]
    props: Map<String, Value>,
    #[serde(default)]
    children: Vec<Block>,
}

fn lookup<'a>(entries: &'a [Entry], name: &str) -> Option<&'a [u8]> {
    entries
        .iter()
        .find(|entry| entry.name == name)
        .map(|entry| entry.bytes.as_slice())
}

/// 读一行清单。认不出的键进 unknown，写回时带回去。
fn read_manifest(text: &str) -> Result<Manifest, ParseError> {
    let mut object: Map<String, Value> = match serde_json::from_str(text) {
        Ok(Value::Object(object)) => object,
        Ok(_) => return Err(ParseError::BadManifest("清单不是一个对象".to_string())),
        Err(error) => return Err(ParseError::BadManifest(error.to_string())),
    };
    let format = match object.remove("format") {
        Some(Value::Number(number)) => number
            .as_u64()
            .and_then(|value| u32::try_from(value).ok())
            .ok_or_else(|| ParseError::BadManifest("\"format\" 不是版本号".to_string()))?,
        Some(_) => return Err(ParseError::BadManifest("\"format\" 不是版本号".to_string())),
        None => return Err(ParseError::BadManifest("清单里没有 \"format\"".to_string())),
    };
    let text = match object.remove("text") {
        Some(Value::String(text)) => text,
        _ => return Err(ParseError::BadManifest("清单里没有 \"text\"".to_string())),
    };
    Ok(Manifest {
        format,
        text,
        unknown: object,
    })
}

/// 读正文，核对结构。
fn read_body(text: &str) -> Result<WireDoc, ParseError> {
    let mut value: Value =
        serde_json::from_str(text).map_err(|error| ParseError::BadBody(error.to_string()))?;
    take_root_kind(&mut value)?;
    let root: WireDoc =
        serde_json::from_value(value).map_err(|error| ParseError::BadBody(error.to_string()))?;
    check_ids(&root)?;
    Ok(root)
}

/// 文件里根块的 type 必须写出来且只能是 doc。核对完把它从对象里拿掉：树里不存这个字段，
/// 留着它会当成一个属性写回去，和真正写出来的 type 重名。
fn take_root_kind(value: &mut Value) -> Result<(), ParseError> {
    // 不是对象的值由解析器报，这里没有根块可看
    let Some(root) = value.as_object_mut() else {
        return Ok(());
    };
    match root.remove("type") {
        Some(Value::String(kind)) if kind == ROOT_KIND => Ok(()),
        Some(Value::String(kind)) => Err(ParseError::RootType { found: kind }),
        // 类型写成了数字之类：当成写了别的类型报，值是它的 JSON 写法
        Some(other) => Err(ParseError::RootType {
            found: other.to_string(),
        }),
        None => Err(ParseError::MissingRootType),
    }
}

/// 结构校验：根块和每个块的 id 非空，块的类型名非空，id 在一篇里唯一。
fn check_ids(root: &WireDoc) -> Result<(), ParseError> {
    if root.id.trim().is_empty() {
        return Err(ParseError::EmptyId);
    }
    let mut seen: HashSet<&str> = HashSet::from([root.id.as_str()]);
    for block in Blocks::new(&root.children) {
        if block.id.trim().is_empty() {
            return Err(ParseError::EmptyId);
        }
        if block.block_type.as_str().trim().is_empty() {
            return Err(ParseError::EmptyType {
                id: block.id.clone(),
            });
        }
        if !seen.insert(block.id.as_str()) {
            return Err(ParseError::DuplicateId {
                id: block.id.clone(),
            });
        }
    }
    Ok(())
}
