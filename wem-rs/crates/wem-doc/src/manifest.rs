//! 清单：包里唯一指明格式版本和正文条目名的地方。
//!
//! 清单只有两样，写出来永远是一行。别的工具写进来的键收在 unknown 里，写回时原样带回。

use serde_json::{Map, Value};

/// 包格式的版本。格式变了就写一次性的迁移把所有包升上去，不留两种读法。
pub(super) const FORMAT: u32 = 1;

/// 清单的条目名，固定的。
pub(super) const MANIFEST_ENTRY: &str = "manifest.json";

/// 新包里正文条目的名字。老包的清单里写的是哪个条目，就读哪个。
pub(super) const TEXT_ENTRY: &str = "doc.json";

/// 清单读出来的三样东西。
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Manifest {
    pub(super) format: u32,
    pub(super) text: String,
    /// 认不出的键，写回时原样带回。
    pub(super) unknown: Map<String, Value>,
}

impl Manifest {
    /// 规范形式。键按键名排，所以 format 永远在 text 前面；一键规范化之后字节稳定。
    pub(super) fn to_text(&self) -> String {
        let mut object = Map::new();
        object.insert("format".to_string(), Value::from(self.format));
        object.insert("text".to_string(), Value::from(self.text.clone()));
        object.extend(self.unknown.clone());
        Value::Object(object).to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manifest_is_one_line_with_format_first() {
        let manifest = Manifest {
            format: FORMAT,
            text: TEXT_ENTRY.to_string(),
            unknown: Map::new(),
        };
        assert_eq!(
            manifest.to_text(),
            r#"{"format":1,"text":"doc.json"}"#,
            "现有包里的清单就是这个字节串"
        );
    }

    #[test]
    fn keys_written_by_other_tools_are_carried_along() {
        let manifest = Manifest {
            format: FORMAT,
            text: TEXT_ENTRY.to_string(),
            unknown: Map::from_iter([("x-tool".to_string(), Value::from("v0"))]),
        };
        assert_eq!(
            manifest.to_text(),
            r#"{"format":1,"text":"doc.json","x-tool":"v0"}"#
        );
    }
}
