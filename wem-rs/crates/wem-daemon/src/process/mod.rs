//! 进程层面的兜底：日志、退出时收走拉起的子进程、没有连接又没有活干时退休。

pub(crate) mod logging;
pub(crate) mod process_lifetime;
pub(crate) mod retirement;
