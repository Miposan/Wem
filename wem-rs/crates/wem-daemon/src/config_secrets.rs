//! 配置里敏感值的判定 —— 「这个值是打码值吗」
//!
//! 前缀本身是两端约定（前端把 *** 开头的值原样传回表示没改动），常量住在
//! wem_protocol::settings::secrets；判定只有 daemon 用得上，跟打码/还原一起留在
//! 写文件的那一端（打码与还原在 api/methods/secrets）。

use wem_protocol::settings::MASKED_KEY_PREFIX;

/// 是否为打码值（未修改的回传形态）
pub(crate) fn is_masked_key(key: &str) -> bool {
    key.starts_with(MASKED_KEY_PREFIX)
}
