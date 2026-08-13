//! Exec — 持久进程执行（任务环境化）
//!
//! 对齐 Codex unified_exec 的机制，给 agent 提供能"活着"的进程：
//! - `exec_command` 用 PTY（伪终端）起进程，进程跨工具调用存活
//! - `write_stdin` 向运行中的进程写输入 / 轮询新输出
//! - [`ExecManager`] 持 `process_id → 进程` 映射（上限 [`MAX_PROCESSES`]）
//!
//! 与一次性 `shell_exec`（`Command::output()`）的区别：
//! 一次性的等命令结束；这里"等一阵子（yield）"，没跑完就把进程交还，
//! 之后可继续接管。这让长驻进程（测试服务器 / watch / REPL / 交互式工具）成为可能。

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[cfg(target_os = "windows")]
use std::process::{Command as StdCommand, Stdio};
#[cfg(not(target_os = "windows"))]
use portable_pty::{native_pty_system, Child as PtyChild, CommandBuilder, PtySize};
use tokio::sync::Notify;
use tokio::time::Duration;

/// 并发存活进程上限（对齐 Codex 的 64 个）
const MAX_PROCESSES: usize = 64;
/// 输出缓冲上限（字节）：超出的头部被丢弃并打省略标记，防长输出撑爆上下文
const OUTPUT_CAP_BYTES: usize = 512 * 1024;

// ─── 输出日志 ──────────────────────────────────────────────────

/// 进程输出累积日志（带容量上限 + 读偏移，支持增量读取）。
/// 增量读取：每次 `drain_increment()` 返回自上次调用以来的新输出，
/// 超容量时丢弃最旧字节并打省略标记。
#[derive(Default)]
struct OutputLog {
    data: Vec<u8>,
    cap: usize,
    /// 上次返回到的位置（data 内偏移）
    read_at: usize,
    /// 因超容量被丢弃的头部字节数（用于省略标记）
    dropped_head: usize,
}

impl OutputLog {
    fn new(cap: usize) -> Self {
        Self { data: Vec::new(), cap, read_at: 0, dropped_head: 0 }
    }

    fn push(&mut self, bytes: &[u8]) {
        self.data.extend_from_slice(bytes);
        if self.data.len() > self.cap {
            let drop = self.data.len() - self.cap;
            self.dropped_head += drop;
            self.data.drain(..drop);
            // read_at 随丢弃前移（丢弃的必然是最旧的已读/未读字节）
            self.read_at = self.read_at.saturating_sub(drop);
        }
    }

    /// 自上次调用以来的新输出（若发生过丢弃，前面补省略标记）
    fn drain_increment(&mut self) -> String {
        let start = self.read_at;
        self.read_at = self.data.len();
        let mut out = String::new();
        if self.dropped_head > 0 {
            out.push_str(&format!("\n[... {} bytes earlier omitted ...]\n", self.dropped_head));
        }
        out.push_str(&String::from_utf8_lossy(&self.data[start..]));
        out
    }
}

// ─── 进程输出 ──────────────────────────────────────────────────

/// `yield_output` 的结果：进程当前状态 + 自上次以来的新输出
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ProcessOutput {
    pub process_id: u64,
    /// 本次调用新增的输出（UTF-8 损失转换）
    pub output: String,
    /// 进程是否仍在运行
    pub running: bool,
    /// 进程退出码（已退出时有值）
    pub exit_code: Option<i32>,
}

// ─── 子进程抽象（Unix PTY / Windows 管道）─────────────────────

/// 统一子进程句柄：Unix 用 PTY，Windows 用普通管道。
///
/// 【为什么 Windows 不用 PTY（ConPTY）】
/// 实测 portable-pty 的 ConPTY 在本环境有三个致命问题：
/// 1. 子进程退出后输出 pipe **不返回 EOF**（ConPTY 对象独立于子进程存活，写端不关，
///    读线程永远阻塞，`running` 恒为 true）；
/// 2. 初始化产生 `\x1b[6n` DSR 噪音；
/// 3. `master` 提前 drop 会关闭 ConPTY，生命周期脆弱。
/// 普通管道（std::process）：stdout EOF 可靠对应进程退出、无噪音、无生命周期陷阱。
/// Unix 的 PTY 成熟可靠，保留。
enum ProcChild {
    /// Unix PTY 子进程
    #[cfg(not(target_os = "windows"))]
    Pty(Box<dyn PtyChild + Send + Sync>),
    /// Windows 管道子进程
    #[cfg(target_os = "windows")]
    Std(std::process::Child),
}

impl ProcChild {
    /// 尝试取退出码（进程未退出返回 None）
    fn try_wait(&mut self) -> std::io::Result<Option<i32>> {
        match self {
            #[cfg(not(target_os = "windows"))]
            ProcChild::Pty(c) => Ok(c.try_wait()?.map(|s| s.exit_code() as i32)),
            #[cfg(target_os = "windows")]
            ProcChild::Std(c) => Ok(c.try_wait()?.and_then(|s| s.code())),
        }
    }


    /// 终止**整棵进程树**。Windows：只杀 powershell 包装会让孙进程（如 `npm run dev` 的
    /// node）存活并持有 stdout 管道写端 → 读线程永不 EOF、进程泄漏。用 `taskkill /T /F` 连根杀。
    fn kill_tree(&mut self) -> std::io::Result<()> {
        match self {
            #[cfg(not(target_os = "windows"))]
            ProcChild::Pty(c) => {
                // Unix：sh 经 setsid() 成为进程组 leader（pid == 组 id），`kill -9 -pid`
                // 杀整个进程组（含孙进程）——否则孙进程持有 PTY slave，读线程永不 EOF。
                if let Some(pid) = c.process_id() {
                    let _ = std::process::Command::new("kill").args(["-9", &format!("-{pid}")]).status();
                }
                c.kill()
            }
            #[cfg(target_os = "windows")]
            ProcChild::Std(c) => {
                let pid = c.id();
                let _ = StdCommand::new("taskkill")
                    .args(["/PID", &pid.to_string(), "/T", "/F"])
                    .status();
                c.kill()
            }
        }
    }
}

/// 进程输出流 EOF 后收退出码：进程句柄 signal 可能比 stdout 关闭晚一瞬，
/// 短重试（最多 200ms）避免拿到 None（EOF 本身已证进程退出）。
fn collect_exit_code(child: &Arc<Mutex<Option<ProcChild>>>) -> Option<i32> {
    for _ in 0..10 {
        if let Some(code) = child.lock().unwrap().as_mut().and_then(|c| c.try_wait().ok().flatten()) {
            return Some(code);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

// ─── ExecProcess ───────────────────────────────────────────────

/// 一个跨工具调用存活的进程（Unix 走 PTY，Windows 走管道）。
///
/// 内部结构：
/// - 子进程的 stdout/输出 reader 在后台任务持续读（写入 [`OutputLog`] + `Notify`）
/// - `writer` 用于 `write_stdin`
/// - `closed` 标记进程结束（读线程 EOF 或显式 terminate）
pub struct ExecProcess {
    id: u64,
    /// 子进程句柄（后台读线程也要 try_wait 拿退出码，故 Arc 共享）
    child: Arc<Mutex<Option<ProcChild>>>,
    log: Arc<Mutex<OutputLog>>,
    notify: Arc<Notify>,
    closed: Arc<AtomicBool>,
    exit_code: Arc<Mutex<Option<i32>>>,
    /// Arc 共享：write_stdin 的同步写放进 blocking 线程（子进程不读 stdin 时写会阻塞）
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
}

impl ExecProcess {
    /// 起新进程并启动后台读输出任务。平台分发：Windows 管道 / Unix PTY。
    #[cfg(target_os = "windows")]
    pub async fn spawn(id: u64, command: &str, workdir: Option<&Path>) -> Result<Arc<Self>, String> {
        Self::spawn_pipe(id, command, workdir).await
    }

    /// Unix 版：PTY 起进程。
    #[cfg(not(target_os = "windows"))]
    pub async fn spawn(id: u64, command: &str, workdir: Option<&Path>) -> Result<Arc<Self>, String> {
        Self::spawn_pty(id, command, workdir).await
    }

    /// Windows：普通管道 + PowerShell 默认 shell。
    ///
    /// - 默认 shell 用 PowerShell（现代 Windows 默认；cmd /C 会破坏 `$_.Name` 等
    ///   PowerShell 语法，实测输出变成命令文本回显）
    /// - 前置设置 UTF-8 输出编码，保证中文输出按 UTF-8 进入管道（否则 GBK 乱码）
    /// - stdout + stderr 双读线程，写入同一 [`OutputLog`]
    #[cfg(target_os = "windows")]
    async fn spawn_pipe(id: u64, command: &str, workdir: Option<&Path>) -> Result<Arc<Self>, String> {
        let effective = format!("[Console]::OutputEncoding=[Text.Encoding]::UTF8; {}", command);
        let mut cmd = StdCommand::new("powershell");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", &effective])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(dir) = workdir {
            cmd.current_dir(dir);
        }
        let mut child = cmd.spawn().map_err(|e| format!("spawn 失败: {e}"))?;
        let stdout = child.stdout.take().ok_or_else(|| "stdout 管道不可用".to_string())?;
        let stderr = child.stderr.take().ok_or_else(|| "stderr 管道不可用".to_string())?;
        let stdin = child.stdin.take().ok_or_else(|| "stdin 管道不可用".to_string())?;

        let log = Arc::new(Mutex::new(OutputLog::new(OUTPUT_CAP_BYTES)));
        let notify = Arc::new(Notify::new());
        let closed = Arc::new(AtomicBool::new(false));
        let exit_code = Arc::new(Mutex::new(None));
        let child = Arc::new(Mutex::new(Some(ProcChild::Std(child))));

        // 读线程：阻塞读 stdout → log + notify；EOF（进程退出）→ 收退出码 + closed
        {
            let (log_t, notify_t, closed_t, exit_code_t, child_t) = (
                Arc::clone(&log),
                Arc::clone(&notify),
                Arc::clone(&closed),
                Arc::clone(&exit_code),
                Arc::clone(&child),
            );
            let mut reader = Box::new(stdout) as Box<dyn Read + Send>;
            let reader_task = tokio::task::spawn_blocking(move || {
                let mut buf = [0u8; 8192];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => {
                            // stdout 管道关闭 = 进程退出；收退出码
                            if let Some(code) = collect_exit_code(&child_t) {
                                *exit_code_t.lock().unwrap() = Some(code);
                            }
                            closed_t.store(true, Ordering::Release);
                            notify_t.notify_waiters();
                            break;
                        }
                        Ok(n) => {
                            log_t.lock().unwrap().push(&buf[..n]);
                            notify_t.notify_waiters();
                        }
                    }
                }
            });
            let _ = reader_task;
        }

        // stderr 读线程：同样写入 log（进程报错信息合并到输出）
        {
            let (log_t, notify_t) = (Arc::clone(&log), Arc::clone(&notify));
            let mut reader = Box::new(stderr) as Box<dyn Read + Send>;
            let err_task = tokio::task::spawn_blocking(move || {
                let mut buf = [0u8; 8192];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            log_t.lock().unwrap().push(&buf[..n]);
                            notify_t.notify_waiters();
                        }
                    }
                }
            });
            let _ = err_task;
        }

        Ok(Arc::new(Self {
            id,
            child,
            log,
            notify,
            closed,
            exit_code,
            writer: Arc::new(Mutex::new(Box::new(stdin))),
        }))
    }

    /// Unix：PTY 起进程。
    #[cfg(not(target_os = "windows"))]
    async fn spawn_pty(id: u64, command: &str, workdir: Option<&Path>) -> Result<Arc<Self>, String> {
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize { rows: 40, cols: 160, pixel_width: 0, pixel_height: 0 })
            .map_err(|e| format!("openpty 失败: {e}"))?;

        // Unix 默认 shell：sh -c（与 shell_exec 一致）
        let mut cmd = CommandBuilder::new("sh");
        cmd.arg("-c");
        cmd.arg(command);
        if let Some(dir) = workdir {
            cmd.cwd(dir);
        }

        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| format!("spawn 失败: {e}"))?;
        drop(pair.slave);

        let mut reader = pair.master.try_clone_reader().map_err(|e| format!("reader: {e}"))?;
        let writer = pair.master.take_writer().map_err(|e| format!("writer: {e}"))?;

        let log = Arc::new(Mutex::new(OutputLog::new(OUTPUT_CAP_BYTES)));
        let notify = Arc::new(Notify::new());
        let closed = Arc::new(AtomicBool::new(false));
        let exit_code = Arc::new(Mutex::new(None));
        let child = Arc::new(Mutex::new(Some(ProcChild::Pty(child))));

        // 后台读：阻塞 read → log + notify；EOF → 查退出码 + closed。
        // `master`（持有 PTY 对象）必须一并交给读线程持有——否则 spawn 返回时
        // master drop 关闭 PTY，读线程若稍后才开始读可能读到 EOF，命令输出全丢。
        {
            let (log_t, notify_t, closed_t, exit_code_t, child_t) =
                (Arc::clone(&log), Arc::clone(&notify), Arc::clone(&closed), Arc::clone(&exit_code), Arc::clone(&child));
            // 把 master 从 pair 取出（reader/writer 已克隆，借用已结束）
            let master = pair.master;
            let reader_task = tokio::task::spawn_blocking(move || {
                // 保持 PTY 对象存活到读完（EOF 后此处才 drop）
                let _pty_guard = master;
                let mut buf = [0u8; 8192];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => {
                            // 进程输出结束：收退出码（短重试避免句柄 signal 延迟竞态）
                            if let Some(code) = collect_exit_code(&child_t) {
                                *exit_code_t.lock().unwrap() = Some(code);
                            }
                            closed_t.store(true, Ordering::Release);
                            notify_t.notify_waiters();
                            break;
                        }
                        Ok(n) => {
                            log_t.lock().unwrap().push(&buf[..n]);
                            notify_t.notify_waiters();
                        }
                    }
                }
            });
            // JoinHandle drop 不取消任务（runtime 存活期间任务继续跑）
            let _ = reader_task;
        }

        Ok(Arc::new(Self {
            id,
            child,
            log,
            notify,
            closed,
            exit_code,
            writer: Arc::new(Mutex::new(writer)),
        }))
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn has_exited(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// 收集输出直到超时或进程结束，返回增量。
    /// `yield_time` = 等待新输出的时间上限（不是杀进程的超时）。
    pub async fn yield_output(&self, yield_time: Duration) -> ProcessOutput {
        let deadline = tokio::time::Instant::now() + yield_time;
        loop {
            // 进程结束 → 立即返回
            if self.has_exited() {
                break;
            }
            // 等到 notify（新输出）或超时
            let notified = tokio::time::timeout_at(deadline, self.notify.notified()).await;
            if notified.is_err() {
                break; // 超时
            }
            // notify 可能有多个 waiter 或信号丢失，循环再查一次 closed
        }
        let output = self.log.lock().unwrap().drain_increment();
        ProcessOutput {
            process_id: self.id,
            output,
            running: !self.has_exited(),
            exit_code: *self.exit_code.lock().unwrap(),
        }
    }

    /// 向进程写 stdin（交互）。空字符串 = 仅轮询（等效 yield 短超时）。
    pub async fn write_stdin(&self, chars: &str) -> Result<ProcessOutput, String> {
        if !chars.is_empty() {
            let bytes: Vec<u8> = chars.as_bytes().to_vec();
            let writer = Arc::clone(&self.writer);
            // try_lock 先拿锁：若上次超时遗留的阻塞线程还占着锁，立即返回错误而非
            // 继续 spawn_blocking（避免阻塞线程 + 锁持续累积，最终锁死 write_stdin）。
            if !writer.try_lock().is_ok() {
                return Err("write_stdin 被占用（上次写入超时未完成），稍后再试".to_string());
            }
            // 同步写放进 blocking 线程 + 5s 超时：子进程不读 stdin 时 write_all 会阻塞在
            // 满管道上，直接 await 会卡死 tokio worker（且无法被 CancellationToken 中断）。
            // 逐层解包：timeout(Elapsed) → spawn_blocking(JoinError) → 闭包(Result<(),String>)
            let _ = tokio::time::timeout(
                Duration::from_secs(5),
                tokio::task::spawn_blocking(move || -> Result<(), String> {
                    let mut w = writer.lock().unwrap();
                    w.write_all(&bytes).map_err(|e| format!("write_stdin 失败: {e}"))?;
                    w.flush().map_err(|e| format!("flush 失败: {e}"))
                }),
            )
            .await
            .map_err(|_| "write_stdin 超时（子进程未读取 stdin）".to_string())?
            .map_err(|e| e.to_string())?;
        }
        // 等待一小段让输出返回
        Ok(self.yield_output(Duration::from_millis(200)).await)
    }

    /// 终止进程（Windows 杀整棵进程树，避免孙进程持有 stdout 管道）
    pub fn terminate(&self) {
        if let Some(child) = self.child.lock().unwrap().as_mut() {
            let _ = child.kill_tree();
        }
        self.closed.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }
}

impl Drop for ExecProcess {
    fn drop(&mut self) {
        self.terminate();
    }
}

// ─── ExecManager ──────────────────────────────────────────────

/// 进程管理器：跨工具调用存活的进程注册表。
/// 由 AgentLoop 持有，注入每个 [`crate::agent::tools::ToolContext`]。
pub struct ExecManager {
    processes: Mutex<HashMap<u64, Arc<ExecProcess>>>,
    next_id: AtomicU64,
    max: usize,
}

impl ExecManager {
    pub fn new() -> Self {
        Self { processes: Mutex::new(HashMap::new()), next_id: AtomicU64::new(1), max: MAX_PROCESSES }
    }

    /// 起新进程并注册。超上限时拒绝（提示先终止旧进程）。
    pub async fn spawn(&self, command: &str, workdir: Option<&Path>) -> Result<u64, String> {
        // 先清理已退出进程（防僵尸堆积到上限后，exec_command 永久锁死）
        self.reap_exited();
        {
            let procs = self.processes.lock().unwrap();
            if procs.len() >= self.max {
                return Err(format!("并发进程已达上限 {}（可先终止部分进程再重试）", self.max));
            }
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let process = ExecProcess::spawn(id, command, workdir).await?;
        self.processes.lock().unwrap().insert(id, Arc::clone(&process));
        Ok(id)
    }

    /// 按 id 取进程；不存在返回 None
    pub fn get(&self, id: u64) -> Option<Arc<ExecProcess>> {
        self.processes.lock().unwrap().get(&id).cloned()
    }

    /// 移除并终止进程（进程退出后清理注册）
    pub fn remove(&self, id: u64) {
        if let Some(p) = self.processes.lock().unwrap().remove(&id) {
            p.terminate();
        }
    }

    /// 清理所有已结束的进程（防止僵尸堆积）
    pub fn reap_exited(&self) {
        let mut procs = self.processes.lock().unwrap();
        procs.retain(|_, p| !p.has_exited());
    }
}

impl Default for ExecManager {
    fn default() -> Self {
        Self::new()
    }
}

// ─── 单元测试 ──────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// 长命令（约 2-3 秒）：Windows 走 PowerShell 语法，Unix 走 sh
    fn slow_cmd() -> &'static str {
        if cfg!(target_os = "windows") {
            "echo hello; Start-Sleep -Seconds 2"
        } else {
            "sh -c 'echo hello; sleep 2'"
        }
    }

    // Windows 走普通管道（std::process），Unix 走 PTY，两者在测试环境都可靠。
    #[tokio::test]
    async fn spawn_yields_then_reports_exit() {
        let manager = ExecManager::new();
        let pid = manager.spawn(slow_cmd(), None).await.expect("spawn 应成功");
        let proc = manager.get(pid).expect("刚 spawn 的进程应可查");

        // 短 yield：进程应在运行中（命令要 2-3 秒）
        let out = proc.yield_output(Duration::from_millis(100)).await;
        assert!(out.process_id == pid, "返回值应带 process_id");
        assert!(out.running, "短 yield 时命令应还在跑");

        // 长 yield：等命令结束，拿到退出码
        let out2 = proc.yield_output(Duration::from_secs(10)).await;
        assert!(out2.exit_code.is_some(), "命令结束后应有退出码, got: {out2:?}");
        assert!(!out2.running, "结束后 running 应为 false");

        // 已结束的进程：yield 立即返回、不 panic
        let out3 = proc.yield_output(Duration::from_millis(50)).await;
        assert!(out3.exit_code.is_some());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn write_stdin_interacts_with_process() {
        let manager = ExecManager::new();
        // cat 从 stdin 读到 EOF，echo 每一行 —— 可交互验证
        let pid = manager.spawn("sh -c 'cat'", None).await.expect("spawn");
        let proc = manager.get(pid).unwrap();

        let out = proc.write_stdin("hello\n").await.expect("写入 stdin");
        assert!(out.output.contains("hello"), "cat 应 echo 输入, got: {:?}", out.output);

        proc.terminate();
        assert!(proc.has_exited() || proc.exit_code.lock().unwrap().is_some());
    }

    #[tokio::test]
    async fn manager_rejects_missing_process() {
        let manager = ExecManager::new();
        assert!(manager.get(999).is_none(), "不存在的 process_id 应返回 None");
    }
}
