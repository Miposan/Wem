//! 清单：包里唯一指明格式版本和正文位置的地方。
//!
//! 清单只有两样，键的顺序固定，写出来永远是一行。清单先于正文，读包的步骤是先找它。

/// 包格式的版本。格式变了就写一次性的迁移把所有包升上去，不留两种读法。
pub const FORMAT: u32 = 1;

/// 清单的条目名，固定的。
pub const MANIFEST_ENTRY: &str = "manifest.json";

/// 新包里正文条目的名字。老包的清单里写的是哪个条目，就读哪个。
pub const TEXT_ENTRY: &str = "doc.json";

// ─── 清单 ────────────────────────────────────────────────────────

/// 清单只有两样：包格式的版本号，正文条目的名字。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct Manifest {
    pub(super) format: u32,
    pub(super) text: String,
}

impl Manifest {
    pub(super) fn current() -> Self {
        Self {
            format: FORMAT,
            text: TEXT_ENTRY.to_string(),
        }
    }

    pub(super) fn to_canonical(&self) -> String {
        // serde_json 的对象按键名排序，所以 format 永远在 text 前面
        serde_json::json!({ "format": self.format, "text": self.text }).to_string()
    }
}
