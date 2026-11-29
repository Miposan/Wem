//! 配置里敏感值的打码约定
//!
//! 前缀是两端约定：前端把 *** 开头的值原样传回，意思就是「这一格没改动」
//! （Web / VSCode 的设置页手抄了这个前缀），所以常量住在接口层。「这个值是不是
//! 打码值」的判定只有 daemon 用得上，在 wem-daemon 的 config/validate。

/// 打码 key 的前缀标记。配置读出时被换成 *** + 尾 4 位（原文不出 daemon）；
/// 表单原样传回 = 未修改，daemon 按此还原旧值。provider 的 api_key 与 MCP
/// server 的 env / headers 值共用这一套
pub const MASKED_KEY_PREFIX: &str = "***";
