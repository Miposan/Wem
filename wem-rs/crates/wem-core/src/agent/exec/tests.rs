//! Exec 模块测试

use super::*;
use tokio::time::Duration;

/// 长命令（约 2-3 秒）：Windows 走 PowerShell 语法，Unix 走 sh
fn slow_cmd() -> &'static str {
    if cfg!(target_os = "windows") {
        "echo hello; Start-Sleep -Seconds 2"
    } else {
        "sh -c 'echo hello; sleep 2'"
    }
}

#[tokio::test]
async fn spawn_yields_then_reports_exit() {
    let manager = ExecManager::new();
    let pid = manager.spawn(slow_cmd(), None).await.expect("spawn 应成功");
    let proc = manager.get(pid).expect("刚 spawn 的进程应可查");

    let out = proc.yield_output(Duration::from_millis(100)).await;
    assert_eq!(out.process_id, pid);
    assert!(out.running, "短 yield 时命令应还在跑");

    let out2 = proc.yield_output(Duration::from_secs(10)).await;
    assert!(out2.exit_code.is_some(), "命令结束后应有退出码, got: {out2:?}");
    assert!(!out2.running);

    let out3 = proc.yield_output(Duration::from_millis(50)).await;
    assert!(out3.exit_code.is_some());
}

#[cfg(unix)]
#[tokio::test]
async fn write_stdin_interacts_with_process() {
    let manager = ExecManager::new();
    let pid = manager.spawn("sh -c 'cat'", None).await.expect("spawn");
    let proc = manager.get(pid).unwrap();

    let out = proc.write_stdin("hello\n").await.expect("写入 stdin");
    assert!(out.output.contains("hello"), "cat 应 echo 输入, got: {:?}", out.output);

    proc.terminate();
    assert!(proc.has_exited());
}

#[tokio::test]
async fn manager_rejects_missing_process() {
    let manager = ExecManager::new();
    assert!(manager.get(999).is_none());
}
