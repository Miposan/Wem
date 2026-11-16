//! ExecProcess — 跨工具调用存活的进程（Unix PTY / Windows 管道）
//!
//! 内部：后台读线程持续读 stdout → OutputLog + Notify；
//! writer 用于写 stdin（shell_exec 的 stdin 参数）；closed 标记进程结束。

use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{Mutex as AsyncMutex, Notify};

use super::child::{ProcChild, collect_exit_code};
use super::output_log::OutputLog;

/// 输出缓冲上限（字节）
const OUTPUT_CAP_BYTES: usize = 512 * 1024;

/// yield_output 的结果
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ProcessOutput {
    pub process_id: u64,
    pub output: String,
    pub running: bool,
    pub exit_code: Option<i32>,
}

/// 一个跨工具调用存活的进程
pub struct ExecProcess {
    id: u64,
    child: Arc<Mutex<Option<ProcChild>>>,
    log: Arc<Mutex<OutputLog>>,
    notify: Arc<Notify>,
    closed: Arc<AtomicBool>,
    exit_code: Arc<Mutex<Option<i32>>>,
    writer: Arc<AsyncMutex<Box<dyn Write + Send>>>,
}

impl ExecProcess {
    #[cfg(target_os = "windows")]
    pub async fn spawn(
        id: u64,
        command: &str,
        workdir: Option<&Path>,
    ) -> Result<Arc<Self>, String> {
        Self::spawn_pipe(id, command, workdir).await
    }

    #[cfg(not(target_os = "windows"))]
    pub async fn spawn(
        id: u64,
        command: &str,
        workdir: Option<&Path>,
    ) -> Result<Arc<Self>, String> {
        Self::spawn_pty(id, command, workdir).await
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn has_exited(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// 进程退出码（未退出 = None）
    pub fn exit_code(&self) -> Option<i32> {
        *self.exit_code.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn has_unread_output(&self) -> bool {
        self.log
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .has_unread()
    }

    /// 收集输出直到超时或进程结束
    pub async fn yield_output(&self, yield_time: Duration) -> ProcessOutput {
        let deadline = tokio::time::Instant::now() + yield_time;
        loop {
            if self.has_exited() || self.has_unread_output() {
                break;
            }
            let notified = tokio::time::timeout_at(deadline, self.notify.notified()).await;
            if notified.is_err() {
                break;
            }
        }
        let output = self
            .log
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain_increment();
        ProcessOutput {
            process_id: self.id,
            output,
            running: !self.has_exited(),
            exit_code: *self.exit_code.lock().unwrap_or_else(|e| e.into_inner()),
        }
    }

    /// 向进程写 stdin
    pub async fn write_stdin(&self, chars: &str) -> Result<ProcessOutput, String> {
        if !chars.is_empty() {
            let bytes: Vec<u8> = chars.as_bytes().to_vec();
            let writer = Arc::clone(&self.writer);
            let writer = writer
                .try_lock_owned()
                .map_err(|_| "write_stdin 被占用（上次写入超时未完成），稍后再试".to_string())?;
            let _ = tokio::time::timeout(
                Duration::from_secs(5),
                tokio::task::spawn_blocking(move || -> Result<(), String> {
                    let mut writer = writer;
                    writer
                        .write_all(&bytes)
                        .map_err(|e| format!("write_stdin 失败: {e}"))?;
                    writer.flush().map_err(|e| format!("flush 失败: {e}"))
                }),
            )
            .await
            .map_err(|_| "write_stdin 超时（子进程未读取 stdin）".to_string())?
            .map_err(|e| e.to_string())?;
        }
        Ok(self.yield_output(Duration::from_millis(200)).await)
    }

    /// 终止进程
    pub fn terminate(&self) {
        if let Some(child) = self
            .child
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            let _ = child.kill_tree();
        }
        self.closed.store(true, Ordering::Release);
        self.notify.notify_one();
    }

    // ─── Windows 管道实现 ──────────────────────────────────────

    #[cfg(target_os = "windows")]
    async fn spawn_pipe(
        id: u64,
        command: &str,
        workdir: Option<&Path>,
    ) -> Result<Arc<Self>, String> {
        use std::process::{Command as StdCommand, Stdio};

        let backend = crate::agent::shell::current();
        let mut cmd = StdCommand::new(backend.program());
        cmd.args(backend.command_args(command))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(dir) = workdir {
            cmd.current_dir(dir);
        }

        let mut child = cmd.spawn().map_err(|e| format!("spawn 失败: {e}"))?;
        let stdout = child.stdout.take().ok_or("stdout 管道不可用")?;
        let stderr = child.stderr.take().ok_or("stderr 管道不可用")?;
        let stdin = child.stdin.take().ok_or("stdin 管道不可用")?;

        let (log, notify, closed, exit_code, open_streams) = shared_state(2);
        let child = Arc::new(Mutex::new(Some(ProcChild::Std(child))));

        // stdout 读线程
        spawn_reader(
            stdout,
            Arc::clone(&log),
            Arc::clone(&notify),
            Arc::clone(&closed),
            Arc::clone(&exit_code),
            Arc::clone(&child),
            Arc::clone(&open_streams),
        );
        // stderr 读线程
        spawn_reader(
            stderr,
            log.clone(),
            notify.clone(),
            closed.clone(),
            exit_code.clone(),
            child.clone(),
            open_streams,
        );

        Ok(Arc::new(Self {
            id,
            child,
            log,
            notify,
            closed,
            exit_code,
            writer: Arc::new(AsyncMutex::new(Box::new(stdin))),
        }))
    }

    // ─── Unix PTY 实现 ────────────────────────────────────────

    #[cfg(not(target_os = "windows"))]
    async fn spawn_pty(
        id: u64,
        command: &str,
        workdir: Option<&Path>,
    ) -> Result<Arc<Self>, String> {
        use portable_pty::{CommandBuilder, PtySize, native_pty_system};

        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: 40,
                cols: 160,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| format!("openpty 失败: {e}"))?;

        let backend = crate::agent::shell::current();
        let mut cmd = CommandBuilder::new(backend.program());
        for arg in backend.command_args(command) {
            cmd.arg(&arg);
        }
        if let Some(dir) = workdir {
            cmd.cwd(dir);
        }

        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| format!("spawn 失败: {e}"))?;
        drop(pair.slave);

        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| format!("reader: {e}"))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| format!("writer: {e}"))?;

        let (log, notify, closed, exit_code, open_streams) = shared_state(1);
        let child = Arc::new(Mutex::new(Some(ProcChild::Pty(child))));

        // master 必须随读线程存活（否则 drop 关闭 PTY，输出全丢）
        let master = pair.master;
        let (log_t, notify_t, closed_t, exit_code_t, child_t) = (
            Arc::clone(&log),
            Arc::clone(&notify),
            Arc::clone(&closed),
            Arc::clone(&exit_code),
            Arc::clone(&child),
        );
        tokio::task::spawn_blocking(move || {
            let _pty_guard = master;
            let mut buf = [0u8; 8192];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => {
                        if let Some(code) = collect_exit_code(&child_t) {
                            *exit_code_t.lock().unwrap_or_else(|e| e.into_inner()) = Some(code);
                        }
                        mark_stream_closed(&closed_t, &open_streams);
                        notify_t.notify_one();
                        break;
                    }
                    Ok(n) => {
                        log_t
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push(&buf[..n]);
                        notify_t.notify_one();
                    }
                }
            }
        });

        Ok(Arc::new(Self {
            id,
            child,
            log,
            notify,
            closed,
            exit_code,
            writer: Arc::new(AsyncMutex::new(writer)),
        }))
    }
}

impl Drop for ExecProcess {
    fn drop(&mut self) {
        self.terminate();
    }
}

// ─── 辅助 ──────────────────────────────────────────────────

/// 进程运行时共享句柄集：输出日志 / 唤醒通知 / 已结束标记 / 退出码 /
/// 尚未 EOF 的输出流数。Windows 必须等 stdout、stderr 都关闭才算进程结束。
pub(crate) type SharedState = (
    Arc<Mutex<OutputLog>>,
    Arc<Notify>,
    Arc<AtomicBool>,
    Arc<Mutex<Option<i32>>>,
    Arc<AtomicUsize>,
);

fn shared_state(stream_count: usize) -> SharedState {
    (
        Arc::new(Mutex::new(OutputLog::new(OUTPUT_CAP_BYTES))),
        Arc::new(Notify::new()),
        Arc::new(AtomicBool::new(false)),
        Arc::new(Mutex::new(None)),
        Arc::new(AtomicUsize::new(stream_count)),
    )
}

fn mark_stream_closed(closed: &AtomicBool, open_streams: &AtomicUsize) {
    if open_streams.fetch_sub(1, Ordering::AcqRel) == 1 {
        closed.store(true, Ordering::Release);
    }
}

/// 起 stdout/stderr 读线程（Windows 管道版）
#[cfg(target_os = "windows")]
fn spawn_reader(
    stream: impl Read + Send + 'static,
    log: Arc<Mutex<OutputLog>>,
    notify: Arc<Notify>,
    closed: Arc<AtomicBool>,
    exit_code: Arc<Mutex<Option<i32>>>,
    child: Arc<Mutex<Option<ProcChild>>>,
    open_streams: Arc<AtomicUsize>,
) {
    tokio::task::spawn_blocking(move || {
        let mut reader = Box::new(stream) as Box<dyn Read + Send>;
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => {
                    if let Some(code) = collect_exit_code(&child) {
                        *exit_code.lock().unwrap_or_else(|e| e.into_inner()) = Some(code);
                    }
                    mark_stream_closed(&closed, &open_streams);
                    notify.notify_one();
                    break;
                }
                Ok(n) => {
                    log.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(&buf[..n]);
                    notify.notify_one();
                }
            }
        }
    });
}
