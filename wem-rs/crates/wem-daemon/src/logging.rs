//! Logging — daemon 的日志配置
//!
//! 日志永远写文件：<data_root>/logs/wem-daemon.log（开发模式 data_root 是
//! .wem_develop，见 paths::data_root），一天一个文件，只留最近 7 天。
//! 之所以必须写文件：daemon 通常是别的程序启动它时悄悄拉起来的（TUI 启动时、
//! 桌面端启动时），它往终端打印的内容根本没人能看到。
//! 开发模式（debug 编译出的 exe，或设了 WEM_ENV=dev）会额外把日志打到终端，
//! 方便手动跑的时候直接看。日志级别用 RUST_LOG 环境变量调，不设就是 info。

use std::time::Duration;

use tracing_subscriber::prelude::*;

/// 日志保留天数（按天滚动的清理上限）
const LOG_RETENTION_DAYS: u64 = 7;

/// 初始化全局 tracing。必须在任何组件初始化之前调用（main 第一件事）。
pub(crate) fn init() {
    let dir = wem_protocol::paths::log_dir();
    let file_appender = tracing_appender::rolling::daily(&dir, "wem-daemon.log");
    let file_layer = tracing_subscriber::fmt::layer()
        .with_writer(file_appender)
        .with_ansi(false)
        .with_target(false);
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));

    let dev = wem_protocol::paths::is_dev();
    if dev {
        tracing_subscriber::registry()
            .with(filter)
            .with(file_layer)
            .with(tracing_subscriber::fmt::layer())
            .init();
    } else {
        tracing_subscriber::registry()
            .with(filter)
            .with(file_layer)
            .init();
    }
    tracing::info!(dev, logs = %dir.display(), "logging initialized");
    prune_old_logs(&dir);
}

/// 清理超期日志（按天滚动的旧文件按修改时间判断）
fn prune_old_logs(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let cutoff =
        std::time::SystemTime::now() - Duration::from_secs(60 * 60 * 24 * LOG_RETENTION_DAYS);
    for entry in entries.flatten() {
        let expired = entry
            .metadata()
            .and_then(|m| m.modified())
            .map(|mtime| mtime < cutoff)
            .unwrap_or(false);
        if expired {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prune_only_removes_expired() {
        let dir = std::env::temp_dir().join(format!("wem_log_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // 新文件：留；超期文件：删
        std::fs::write(dir.join("keep.log"), "").unwrap();
        let old = dir.join("old.log");
        std::fs::write(&old, "").unwrap();
        let stale = std::time::SystemTime::now() - Duration::from_secs(60 * 60 * 24 * 8);
        let _ = std::fs::File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(stale);
        prune_old_logs(&dir);
        assert!(dir.join("keep.log").exists());
        assert!(!old.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
