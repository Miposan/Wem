//! 把文档写成 wemd 的字节：清单、正文的规范形式、资源、认不出的条目；写文件时原子替换。
//!
//! 写是严格的：同一篇文档永远写出同一串字节。一个块占一行，键先写 id 和 type，其余按
//! 键名排序，children 永远在最后。读进来时不合规范的空白和键序，写出来就是规范形式——
//! 这是解析再保存时唯一会变的字节。

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::archive::{self, ArchiveError, Entry};
use crate::block::{Block, ROOT_KIND};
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
                bytes: body_text(self).into_bytes(),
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

// ─── 规范形式 ─────────────────────────────────────────────────────

/// 一个块上除 id、type 之外的字段。文本直接给字符串，属性给 JSON 值。
enum Field<'a> {
    Text(&'a str),
    Value(&'a Value),
}

/// 正文的规范形式：根一块，每个块占一行。
fn body_text(document: &Document) -> String {
    let mut out = String::new();
    let mut fields: Vec<(&str, Field)> = vec![("title", Field::Text(document.title()))];
    fields.extend(
        document
            .props()
            .iter()
            .map(|(key, value)| (key.as_str(), Field::Value(value))),
    );
    write_head(&mut out, document.id(), ROOT_KIND, fields);
    write_children(&mut out, document.blocks(), 0);
    out.push('\n');
    out
}

fn write_head(out: &mut String, id: &str, block_type: &str, mut fields: Vec<(&str, Field)>) {
    out.push_str("{\"id\":");
    out.push_str(&json_string(id));
    out.push_str(",\"type\":");
    out.push_str(&json_string(block_type));
    fields.sort_by(|a, b| a.0.cmp(b.0));
    for (key, field) in fields {
        out.push(',');
        out.push_str(&json_string(key));
        out.push(':');
        match field {
            Field::Text(text) => out.push_str(&json_string(text)),
            Field::Value(value) => out.push_str(&json_value(value)),
        }
    }
}

fn write_children(out: &mut String, children: &[Block], depth: usize) {
    if children.is_empty() {
        out.push('}');
        return;
    }
    out.push_str(",\"children\":[\n");
    for (index, child) in children.iter().enumerate() {
        write_node(out, child, depth + 1);
        out.push_str(if index + 1 == children.len() {
            "\n"
        } else {
            ",\n"
        });
    }
    for _ in 0..depth {
        out.push_str("  ");
    }
    out.push_str("]}");
}

fn write_node(out: &mut String, node: &Block, depth: usize) {
    for _ in 0..depth {
        out.push_str("  ");
    }
    let mut fields: Vec<(&str, Field)> = Vec::new();
    if let Some(content) = node.content.as_deref() {
        fields.push(("content", Field::Text(content)));
    }
    if let Some(reference) = node.reference.as_deref() {
        fields.push(("ref", Field::Text(reference)));
    }
    fields.extend(
        node.props
            .iter()
            .map(|(key, value)| (key.as_str(), Field::Value(value))),
    );
    write_head(out, &node.id, node.block_type.as_str(), fields);
    write_children(out, &node.children, depth);
}

/// 字符串只转义 JSON 必须转义的字符，中文原样输出。
fn json_string(text: &str) -> String {
    // 写进内存字符串不会出错
    serde_json::to_string(text).expect("序列化字符串不会失败")
}

fn json_value(value: &Value) -> String {
    // 写进内存字符串不会出错
    serde_json::to_string(value).expect("序列化 JSON 值不会失败")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Op;
    use crate::tests::{document, manifest_entry, pack, text_entry};

    /// 设计稿里的样例，本身就是规范形式
    const SAMPLE: &str = concat!(
        "{\"id\":\"20261123120000-k3v9q2m\",\"type\":\"doc\",\"title\":\"工具系统笔记\",\"children\":[\n",
        "  {\"id\":\"20261123120001-a1b2c3d\",\"type\":\"heading\",\"content\":\"工具系统\",\"level\":1},\n",
        "  {\"id\":\"20261123120002-e4f5g6h\",\"type\":\"paragraph\",\"content\":\"工具来自内置和 MCP 两类，细节见 [存储篇](wem://doc/20261123090000-x7y8z9w)。\"},\n",
        "  {\"id\":\"20261123120003-7h8j9k0\",\"type\":\"render\",\"content\":\"{\\\"type\\\":\\\"bar\\\",\\\"data\\\":[1,2,3]}\",\"height\":300,\"renderer\":\"chart\"},\n",
        "  {\"id\":\"20261123120004-l1m2n3p\",\"type\":\"list\",\"ordered\":false,\"children\":[\n",
        "    {\"id\":\"20261123120005-q4r5s6t\",\"type\":\"list_item\",\"content\":\"第一项\"},\n",
        "    {\"id\":\"20261123120006-u7v8w9x\",\"type\":\"list_item\",\"content\":\"第二项\"}\n",
        "  ]},\n",
        "  {\"id\":\"20261123120008-c4d5e6f\",\"type\":\"image\",\"ref\":\"9f2c7b04d1e6a3c85b0f7d2e4a69c1b3\",\"width\":480}\n",
        "]}\n",
    );

    fn text_of(bytes: &[u8]) -> Vec<u8> {
        archive::read(bytes)
            .expect("刚写出来的包读得回来")
            .into_iter()
            .find(|entry| entry.name == TEXT_ENTRY)
            .expect("包里一定有正文")
            .bytes
    }

    #[test]
    fn the_canonical_form_writes_the_sample_byte_for_byte() {
        let written = document(SAMPLE).to_bytes().expect("写到内存不会失败");
        assert_eq!(
            String::from_utf8(text_of(&written)).expect("正文是 UTF-8"),
            SAMPLE,
            "规范形式读进去再写出来，一个字节都不变"
        );
    }

    #[test]
    fn uneven_input_is_printed_in_canonical_form() {
        let uneven = "{ \"type\":\"doc\", \"title\":\"T\", \"id\":\"d1\",\r\n  \"children\":[ {\"content\":\"x\",\"type\":\"paragraph\",\"id\":\"p1\",\"children\":[]}, {\"id\":\"p2\",\"type\":\"code_block\",\"content\":null} ] }";
        let written = document(uneven).to_bytes().expect("写到内存不会失败");
        assert_eq!(
            String::from_utf8(text_of(&written)).expect("正文是 UTF-8"),
            "{\"id\":\"d1\",\"type\":\"doc\",\"title\":\"T\",\"children\":[\n  {\"id\":\"p1\",\"type\":\"paragraph\",\"content\":\"x\"},\n  {\"id\":\"p2\",\"type\":\"code_block\"}\n]}\n"
        );
    }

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
    fn changing_one_block_changes_only_its_line() {
        let mut document = document(SAMPLE);
        document
            .apply(
                "测试",
                vec![Op::SetContent {
                    id: "20261123120005-q4r5s6t".to_string(),
                    content: "改过了".to_string(),
                    version: 0,
                }],
            )
            .expect("块在文档里，版本是刚读到的");
        let after = String::from_utf8(text_of(&document.to_bytes().expect("写到内存不会失败")))
            .expect("正文是 UTF-8");
        let before_lines: Vec<&str> = SAMPLE.lines().collect();
        let after_lines: Vec<&str> = after.lines().collect();
        assert_eq!(before_lines.len(), after_lines.len(), "行数不该变");
        let changed: Vec<usize> = before_lines
            .iter()
            .zip(&after_lines)
            .enumerate()
            .filter_map(|(index, (before, after))| (before != after).then_some(index))
            .collect();
        assert_eq!(changed, vec![5], "只有被改的那一块所在的行变了");
    }

    #[test]
    fn entries_written_by_other_tools_are_written_back_too() {
        let extra = Entry {
            name: "notes/readme.txt".to_string(),
            bytes: "另一工具写的".as_bytes().to_vec(),
            compressed: true,
        };
        let bytes = pack(&[manifest_entry(), text_entry(SAMPLE), extra.clone()]);
        let written = Document::from_bytes(&bytes)
            .expect("包读得出来")
            .to_bytes()
            .expect("写到内存不会失败");
        let entries = archive::read(&written).expect("刚写出来的包读得回来");
        assert!(entries.contains(&extra), "认不出的条目要原样带回去");
    }

    #[test]
    fn save_replaces_the_file_whole_and_leaves_no_temp_file() {
        let document = document(SAMPLE);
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
