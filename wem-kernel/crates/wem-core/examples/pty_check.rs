//! 真实终端验证 portable-pty / ConPTY 是否可用。
//!
//! 背景：cargo test 的无控制台进程里，Windows ConPTY 读到初始化 null 而非命令输出，
//! 无法在测试环境验证 PTY。本 example 必须在**真实终端**（Windows Terminal / cmd 窗口）跑：
//!
//! ```sh
//! cargo run -p wem-core --example pty_check
//! ```
//!
//! 预期输出包含 `PTY_WORKS`；若只输出 null/空，说明本机 PTY 不可用或需额外配置。

use std::io::Read;
use std::time::{Duration, Instant};

use portable_pty::{native_pty_system, CommandBuilder, PtySize};

fn main() {
    let pty = native_pty_system();
    let pair = pty
        .openpty(PtySize { rows: 24, cols: 80, pixel_width: 0, pixel_height: 0 })
        .expect("openpty");

    let mut cmd = CommandBuilder::new(if cfg!(target_os = "windows") { "cmd" } else { "sh" });
    if cfg!(target_os = "windows") {
        cmd.arg("/C");
        cmd.arg("echo PTY_WORKS && ping -n 2 127.0.0.1");
    } else {
        cmd.arg("-c");
        cmd.arg("echo PTY_WORKS; sleep 1");
    }
    let mut child = pair.slave.spawn_command(cmd).expect("spawn");
    drop(pair.slave);

    // 阻塞读直到 EOF，累计全部输出（命令很快结束）
    let mut collected = Vec::new();
    let mut reader = pair.master.try_clone_reader().expect("reader");
    let mut buf = [0u8; 4096];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => collected.extend_from_slice(&buf[..n]),
            Err(_) => break,
        }
    }
    let _ = child.wait().map_err(|e| eprintln!("wait 失败: {e}"));
    let _ = Instant::now().elapsed(); // 占位避免 Duration 未用告警
    let _ = Duration::ZERO;

    println!("累计 {} 字节", collected.len());
    println!("hex 前 64: {:?}", &collected[..collected.len().min(64)]);
    println!("文本: {:?}", String::from_utf8_lossy(&collected[..collected.len().min(200)]));

    if String::from_utf8_lossy(&collected).contains("PTY_WORKS") {
        println!("\n✅ PTY 工作正常");
    } else {
        println!("\n❌ 未读到命令输出 —— 本机 PTY 可能不可用或需额外配置");
    }
}
