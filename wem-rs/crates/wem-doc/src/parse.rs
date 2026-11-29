//! 从 wemd 的字节读出一篇文档：清单、正文、资源；认不出的部分原样留在文档里。
//!
//! 读是宽容的：清单上多出来的键、不是清单正文资源的条目、正文的空白与键序都读得下来，
//! 写回时原样出去。结构上的错（根不是 doc、块 ID 重复或为空）由正文那一层报（见 body）——
//! 修不了的东西不能装作读懂了。

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::{Map, Value};

use crate::archive::{self, ArchiveError, Entry};
use crate::body::{self, BodyError};
use crate::document::{ASSET_DIR, Asset, Document, Unrecognized, asset_of_entry_name};
use crate::manifest::{FORMAT, MANIFEST_ENTRY, Manifest};

/// 读包失败。
#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    #[error(transparent)]
    Archive(#[from] ArchiveError),
    #[error(transparent)]
    Body(#[from] BodyError),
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
        let body_text = std::str::from_utf8(body_bytes)
            .map_err(|_| ParseError::TextNotUtf8(text_entry.clone()))?;

        let root = body::read(body_text)?;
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
