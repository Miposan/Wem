//! Auth — 本地连接的钥匙文件
//!
//! daemon 只监听 127.0.0.1，但浏览器里的网页 JS 一样能连本机端口——不加
//! 防护的话，访问过的任何网页都能借 daemon 的命令执行工具在你电脑上跑
//! 命令。做法：daemon 首次启动生成随机钥匙文件（数据根下的 token 文件），
//! 客户端连接时带上钥匙，对不上直接拒绝。
//!
//! 客户端分两类：
//! - TUI / Electron 主进程：能读磁盘文件，拿得到钥匙
//! - 网页（包括 Electron 渲染进程）：读不到磁盘文件，永远拿不到钥匙——
//!   Electron 渲染进程经主进程的 IPC 转发拿（preload 白名单暴露）

use std::path::PathBuf;

/// 钥匙文件路径（数据根/token）
pub fn token_path() -> PathBuf {
    crate::paths::data_root().join("token")
}

/// 读钥匙；不存在或为空则生成新的（64 位十六进制字符，两个 UUID v4 拼接，
/// 约 244 bit 随机）写入文件后返回。daemon 启动时调用一次。
pub fn ensure_token() -> String {
    let path = token_path();
    if let Ok(s) = std::fs::read_to_string(&path)
        && !s.trim().is_empty() {
        return s.trim().to_string();
    }
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple(),
    );
    let _ = std::fs::write(&path, &token);
    token
}

/// 只读钥匙（客户端用：TUI / Electron 主进程只拿不生成；空串 = 文件不存在，
/// 此时带空钥匙连接会被新 daemon 拒绝、旧 daemon 放行——错误宁可暴露）。
pub fn read_token() -> String {
    std::fs::read_to_string(token_path())
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// 恒时比较（长度不同直接 false；等长逐字节与折叠，防时序侧信道猜测钥匙）。
/// 本地攻击场景下这是顺手加固，不是主要防线。
pub fn token_matches(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(true, |eq, (x, y)| eq & (x == y))
}

// Tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_is_exact_and_constant_shape() {
        assert!(token_matches("abc", "abc"));
        assert!(!token_matches("abc", "abd"));
        assert!(!token_matches("abc", "ab"));
        assert!(!token_matches("", "x"));
    }
}
