//! 编译期嵌入 git 版本标识（短哈希 + dirty 标记）
//!
//! daemon 的 /api/v1/health 和 server.info RPC 对外报告它，客户端连接时对比
//! 自己的——不一致说明连上了旧版 daemon（常驻进程没重启），提示用户重启。
//! 放 wem-protocol（所有端都依赖它），一份 build.rs 全 workspace 共享。

use std::process::Command;

fn main() {
    // 每次构建都重新取版本（git 子进程毫秒级，代价可忽略）。
    // 曾经盯 .git/HEAD——但 commit 只更新 refs/heads/<branch>，HEAD 文件不变，
    // 版本字符串停留在旧缓存，"新 exe 报旧版本"误导排查（幽灵版本）
    println!("cargo:rerun-always=true");

    let hash = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string());
    // git diff --quiet：退出码 0 = 无改动；非 0 = 有未提交修改
    let dirty = Command::new("git")
        .args(["diff", "--quiet"])
        .output()
        .map(|o| !o.status.success())
        .unwrap_or(false);
    let version = if dirty { format!("{hash}-dirty") } else { hash };

    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR is always set by cargo");
    std::fs::write(
        std::path::Path::new(&out_dir).join("git_version.rs"),
        format!("/// git 短哈希 + dirty 标记（build.rs 编译期生成）\npub const GIT_VERSION: &str = \"{version}\";\n"),
    )
    .expect("write git_version.rs");
}
