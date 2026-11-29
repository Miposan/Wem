//! 把文档写成 wemd 的字节：清单、正文的规范形式、资源、认不出的条目；写文件时原子替换。
//!
//! 写是严格的：同一篇文档永远写出同一串字节。正文的规范形式由 body 打印。

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::archive::{self, ArchiveError, Entry};
use crate::document::Document;
use crate::manifest::{FORMAT, MANIFEST_ENTRY, Manifest, TEXT_ENTRY};

/// 写包失败。
#[derive(Debug, thiserror::Error)]
pub enum WriteError {
    #[error(transparent)]
    Archive(#[from] ArchiveError),
    #[error("{} 不是一个具体的文件路径", .0.display())]
    NotAFile(PathBuf),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

impl Document {
    /// 写成 wemd 的字节。
    pub fn to_bytes(&self) -> Result<Vec<u8>, WriteError> {
        let manifest = Manifest {
            format: FORMAT,
            text: TEXT_ENTRY.to_string(),
            unknown: self.unrecognized().manifest_keys.clone(),
        };
        let mut entries = vec![
            Entry {
                name: MANIFEST_ENTRY.to_string(),
                bytes: manifest.to_text().into_bytes(),
                compressed: true,
            },
            Entry {
                name: TEXT_ENTRY.to_string(),
                bytes: self.text().into_bytes(),
                compressed: true,
            },
        ];
        // 资源按 ID 排，只存不压：图片、音视频已经是压过的，再压一遍只费 CPU
        entries.extend(self.assets().iter().map(|(id, asset)| Entry {
            name: id.entry_name(&asset.extension),
            bytes: asset.bytes.clone(),
            compressed: false,
        }));
        entries.extend(self.unrecognized().entries.iter().cloned());
        Ok(archive::write(&entries)?)
    }

    /// 存成文件。先写同目录下的临时文件，写完再改名替换原文件；中途失败时原文件完好。
    pub fn save(&self, path: &Path) -> Result<(), WriteError> {
        let name = path
            .file_name()
            .ok_or_else(|| WriteError::NotAFile(path.to_path_buf()))?;
        let mut temp_name = OsString::from(".");
        temp_name.push(name);
        temp_name.push(".tmp");
        let temp = path.with_file_name(temp_name);
        let bytes = self.to_bytes()?;
        let saved = std::fs::write(&temp, &bytes).and_then(|()| std::fs::rename(&temp, path));
        if let Err(error) = &saved {
            // 删不掉临时文件没有别的补救办法；原文件没被碰过，报出去的是保存失败本身
            if let Err(cleanup) = std::fs::remove_file(&temp) {
                tracing::warn!(
                    path = %temp.display(),
                    %error,
                    %cleanup,
                    "保存失败，临时文件也没能删掉"
                );
            }
        }
        saved.map_err(WriteError::Io)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{NESTED, document};

    #[test]
    fn entries_are_ordered_and_only_the_text_is_compressed() {
        let asset_id =
            crate::AssetId::from_hex("9f2c7b04d1e6a3c85b0f7d2e4a69c1b3").expect("合法的 ID");
        let document = document(
            "{\"id\":\"d1\",\"type\":\"doc\",\"title\":\"\",\"children\":[\n  {\"id\":\"a1\",\"type\":\"image\",\"ref\":\"9f2c7b04d1e6a3c85b0f7d2e4a69c1b3\"}\n]}\n",
        );
        assert!(document.asset(&asset_id).is_none());
        let written = document.to_bytes().expect("写到内存不会失败");
        let entries = archive::read(&written).expect("刚写出来的包读得回来");
        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(
            names,
            vec![MANIFEST_ENTRY, TEXT_ENTRY],
            "清单在前，正文其后"
        );
        let compressed: Vec<bool> = entries.iter().map(|entry| entry.compressed).collect();
        assert_eq!(compressed, vec![true, true]);
        assert_eq!(
            entries[0].bytes.as_slice(),
            &b"{\"format\":1,\"text\":\"doc.json\"}"[..],
            "清单是规范形式的一行"
        );
    }

    #[test]
    fn entries_written_by_other_tools_are_written_back_too() {
        let extra = Entry {
            name: "notes/readme.txt".to_string(),
            bytes: "另一工具写的".as_bytes().to_vec(),
            compressed: true,
        };
        let bytes = crate::tests::pack(&[
            crate::tests::manifest_entry(),
            crate::tests::text_entry(NESTED),
            extra.clone(),
        ]);
        let written = Document::from_bytes(&bytes)
            .expect("包读得出来")
            .to_bytes()
            .expect("写到内存不会失败");
        let entries = archive::read(&written).expect("刚写出来的包读得回来");
        assert!(entries.contains(&extra), "认不出的条目要原样带回去");
    }

    #[test]
    fn save_replaces_the_file_whole_and_leaves_no_temp_file() {
        let document = document(NESTED);
        // 目录要活到测试结束：随作用域删掉
        let dir = tempfile::tempdir().expect("临时目录建不出来");
        let path = dir.path().join("笔记.wemd");
        document.save(&path).expect("文档存得下来");
        document.save(&path).expect("再存一次也不出错");
        assert_eq!(Document::open(&path).expect("刚存的文件读得回来"), document);
        let left: Vec<OsString> = std::fs::read_dir(dir.path())
            .expect("临时目录读得出来")
            .map(|entry| entry.expect("目录项读得出来").file_name())
            .collect();
        assert_eq!(
            left,
            vec![OsString::from("笔记.wemd")],
            "目录里只有这一个文件"
        );
    }
}
