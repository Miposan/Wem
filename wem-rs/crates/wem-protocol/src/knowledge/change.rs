//! 改一个块的参数：把它放到哪里，改它哪些地方。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

use super::BlockProps;

/// 把一个块放到哪里。插入和移动都用它。
///
/// parent 是要挂进去的父块，不给就是文档根。after 和 before 是同一层里的锚点，
/// 都不给就排到最后。两个都给时 after 优先。锚点必须是那个父块自己的孩子。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Position {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub before: Option<String>,
}

/// content 和 reference 的三种情况在线上是这样分的：键不出现是不动，null 是清掉，
/// 字符串是设成它。serde 默认把 null 读成「没有这个键」，前两种就分不出来了，所以自己读。
fn untouched_or_cleared_or_set<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    // 键不出现时 serde 走的是 default，不会进到这里。进来的至少是「清掉」
    Ok(Some(Option::deserialize(deserializer)?))
}

/// 要改一个块的哪些地方。没给的不动。
///
/// content 和 reference 有三种情况：不给是不动，给字符串是设成它，给 null 是清掉。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
pub struct BlockChange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub block_type: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "untouched_or_cleared_or_set"
    )]
    #[ts(optional)]
    pub content: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "untouched_or_cleared_or_set"
    )]
    #[ts(optional)]
    pub reference: Option<Option<String>>,
    /// 设进去的属性，同名覆盖。不给就是不设。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "Record<string, unknown>")]
    #[ts(optional)]
    pub set_props: Option<BlockProps>,
    /// 删掉的属性。不给就是一个都不删。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub remove_props: Option<Vec<String>>,
}

#[cfg(test)]
mod tests {
    /// content 有三种情况：键不出现是不动，null 是清掉，字符串是设成它
    #[test]
    fn a_change_tells_apart_untouched_and_cleared() {
        let untouched: super::BlockChange = serde_json::from_str("{}").unwrap();
        assert_eq!(untouched.content, None);
        let cleared: super::BlockChange = serde_json::from_str(r#"{"content":null}"#).unwrap();
        assert_eq!(cleared.content, Some(None));
        let set: super::BlockChange = serde_json::from_str(r#"{"content":"正文"}"#).unwrap();
        assert_eq!(set.content, Some(Some("正文".to_string())));
        assert_eq!(untouched.set_props, None);
        assert_eq!(untouched.remove_props, None);
        assert_eq!(
            serde_json::to_value(&untouched).unwrap(),
            serde_json::json!({}),
            "什么都没给的那种，写回去时一个键都不占"
        );
    }
}
