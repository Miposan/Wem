//! 运行参数解析：连接端口与工作目录
//!
//! 客户端只管连接参数：端口由 WEM_PORT 或协议默认值定，工作目录由 -C/--cd
//! 或当前目录定。读 wem.json（providers/hooks）是 daemon 的事。

use std::path::PathBuf;

/// 连接端口：WEM_PORT 覆盖，否则协议默认值。
pub fn resolve_port() -> u16 {
    std::env::var("WEM_PORT")
        .ok()
        .and_then(|p| p.parse::<u16>().ok())
        .unwrap_or_else(wem_protocol::config::default_port)
}

/// 工作目录：-C/--cd 指定（相对路径以 current_dir 解析），缺省 current_dir。
/// 统一 canonicalize + 去 Windows UNC 前缀——保证与 DB 的 workspace 字符串可比。
pub fn resolve_working_dir(cd: Option<PathBuf>) -> Result<PathBuf, Box<dyn std::error::Error>> {
    match cd {
        Some(p) => {
            let abs = if p.is_absolute() {
                p
            } else {
                std::env::current_dir()?.join(p)
            };
            if !abs.is_dir() {
                eprintln!("工作目录不存在: {}", abs.display());
                std::process::exit(1);
            }
            Ok(wem_protocol::project::normalize_workspace(&abs))
        }
        // 缺省也走同一次规范化：两端（客户端 / 会话归属过滤）必须落到同一个字符串
        None => Ok(wem_protocol::project::normalize_workspace(
            &std::env::current_dir()?,
        )),
    }
}
