//! 配置这条链：wem.json 的读写与原子落盘（file）、构建与应用落盘谁先谁后
//! （commit）、落盘前的取值校验与打码判定（validate）、文件形状到内核词汇的
//! 翻译（kernel）、用户设置持久化（settings）、改了自动生效的热重载（watch）。

pub(crate) mod commit;
pub(crate) mod file;
pub(crate) mod kernel;
pub(crate) mod settings;
pub(crate) mod validate;
pub(crate) mod watch;
