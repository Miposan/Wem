//! Knowledge — 知识库
//!
//! Wem 的知识库。事实是一篇文档一个包，放在空间的文件夹里；索引是从包算出来的。
//!
//! - package — 文档包的格式：清单、JSON 块树、资源、块和文档的 ID
//! - index — 索引：从包算出来的行，存进 SQLite，可以随时重建
//! - space — 空间：装着文档包的文件夹，扫描一遍让索引和磁盘对齐。文档只从这里改
//! - ops — 块操作：在树上插入、更新、移动、删除
//! - rules — 块类型的规则：谁能装子块，每种类型的属性和引用长什么样
//! - migrate — 把旧库里的文档导出成包。只在升级的时候跑
//!
//! 块树和操作参数的类型（DocTree、BlockNode、Position、BlockChange）定义在
//! wem-protocol::knowledge，接口和前端用的是同一份。
//! 使用方是 daemon：接口处理调空间，agent 的文档工具也调空间。

#![warn(unreachable_pub)]

pub mod index;
pub mod migrate;
pub mod ops;
pub mod package;
pub mod rules;
pub mod space;
