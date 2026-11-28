//! 块的属性：类型相关，不同类型的键不同

/// 一个块的属性。类型相关，不同类型的键不同，值可以是数字、布尔、字符串或对象。
///
/// 标题的 level、代码块的 language、列表的 ordered、列表项的 checked 都住在这里。
/// 书签、标签、名字、备注也是这里的键，是留给界面用的保留键。
pub type BlockProps = serde_json::Map<String, serde_json::Value>;
