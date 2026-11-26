//! apply_patch 工具 — Codex 风格的多文件补丁。
//!
//! 一个 patch 文本描述对多个文件的增/删/改，逐文件原子提交：同一文件内所有
//! hunks 要么全成功要么全回滚；跨文件独立，部分成功不回滚已应用的文件。
//! 三块：patch 是补丁文本模型与解析（纯函数、零 I/O，格式由它定）；exec 是
//! 落盘执行与定位（编辑守卫、快照、逐 hunk 匹配）；tool 是工具本体（声明、
//! Tool 与 FsTool 实现、注册入口）。

mod exec;
mod patch;
mod tool;

pub(crate) use patch::patch_targets;
pub(crate) use tool::register;
