//! Vocabulary — 引擎共用的词汇：内容块、角色、消息、用量
//!
//! 它们不属于任何一层：内核记历史、三种 wire 投影、客户端投影都用同一套形状。
//! 加一种内容块只动这里，wire 层与内核自动跟上（各自编译期提示漏处理）

pub mod content;
pub mod message;
pub mod role;
pub mod usage;

pub use content::{ContentBlock, ToolArtifactRef};
pub use message::ProviderMessage;
pub use role::Role;
pub use usage::{Usage, from_anthropic_parts, has_any};
