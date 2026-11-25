//! Knowledge — 知识库
//!
//! Wem 的知识库。事实是一篇文档一个包，放在工作空间的文件夹里；索引是从包算出来的。
//!
//! - wemd — 文档包的格式：清单、JSON 块树、资源、块和文档的 ID
//! - index — 索引：从包算出来的行，存进 SQLite，可以随时重建
//! - naming — 文档的文件名和文件夹规则：文件名用标题，文件夹只接受工作空间里的相对路径
//! - workspace — 工作空间：一个文件夹加它的 `.wem`。打开、扫描、改文档都从这里走
//! - ops — 块操作：在树上插入、更新、移动、删除
//! - rules — 块类型的规则：谁能装子块，每种类型的属性和引用长什么样
//! - migrate — 把旧库里的文档导出成包。只在升级的时候跑
//!
//! 块树和操作参数的类型（DocTree、BlockNode、Position、BlockChange）定义在
//! wem-protocol::knowledge，接口和前端用的是同一份。
//! 使用方只有 daemon：接口处理调工作空间。给 agent 用的文档工具还没有做。

#![warn(unreachable_pub)]

pub mod index;
pub mod migrate;
mod naming;
pub mod ops;
pub mod rules;
pub mod wemd;
pub mod workspace;

#[cfg(test)]
mod workspace_tests;
