//! PTY — 让命令以为自己接在终端上（Windows 走 ConPTY，Unix 走原生 pty）
//!
//! 只支持「预设应答」：pty_inputs 按顺序写进主端、每条补一个回车。不做实时
//! 交互——用户终端的 stdin 不接进来。用途是 ssh 首连的 yes、gh auth login 的
//! 选项这类一次性回应。
//!
//! 读到的是终端流（ANSI 转义、CRLF、控制符都在里面），交回结果前用
//! TerminalCleaner 清成纯文本；落盘与截断仍走执行门那一套，本模块只产出事实。
//!
//! 生命周期与普通命令同形：出生即登记（task_output 前台等待期间就能读）、
//! 进程退出即落定、前台等待到点转后台、task_terminate 杀进程。
//!
//! 权限不在这里判：PTY 是同一件工具（shell_exec）的另一种执行方式，命令事实
//! 在判定阶段已经交给权限引擎，执行要的 Clearance 由执行门签发。

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::agent::shell;
use crate::agent::tasks::registry::{TaskOutputSource, TaskStop};
use crate::agent::tasks::{TaskFailureReason, TaskKind, TaskSpawn, TaskStatus};
use crate::agent::tools::ToolContext;

/// 进程退出后给读线程的收尾窗口。关闭 ConPTY 主端会触发 EOF；即使平台
/// 没有及时唤醒阻塞中的读，也只能截断这次快照，不能让任务永久停在 Running。
const OUTPUT_DRAIN_TIMEOUT: Duration = Duration::from_secs(1);
const CURSOR_POSITION_QUERY: &[u8] = b"\x1b[6n";
const CURSOR_POSITION_REPORT: &[u8] = b"\x1b[1;1R";

/// PTY 建不起来（平台不支持、被禁用）：调用方回退普通路径，并在结果里明写
/// 降级过——不许静默降级
pub(crate) struct PtyUnavailable(pub String);

/// 测试用的强制降级开关：平台真不支持的情况在测试里复现不出来，
/// 用它把「PTY 不可用 → 回退并写明」这条契约钉住。正式构建里没有这段
#[cfg(test)]
static FORCE_UNAVAILABLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
pub(crate) fn force_unavailable(forced: bool) {
    FORCE_UNAVAILABLE.store(forced, std::sync::atomic::Ordering::SeqCst);
}

/// 一次 PTY 调用的输入
pub(crate) struct PtyRequest {
    pub command: String,
    pub workdir: PathBuf,
    pub inputs: Vec<String>,
    pub run_in_background: bool,
    /// 前台等待上限（与普通路径同一把尺子）
    pub wait: Duration,
}

/// PTY 执行的去向。结果形状（正文、退出码标记、降级说明）归 exec，本模块只
/// 交事实
pub(crate) enum Outcome {
    /// 进程已退出
    Finished { exit: Option<i32>, output: String },
    /// 进程生命周期本身失败了（例如 wait 出错）
    Failed { reason: String, output: String },
    /// run_in_background：出生即交回任务 id
    Started { task_id: String },
    /// 前台等待到点，任务仍在跑
    StillRunning { task_id: String },
    /// 用户中断（已杀进程）
    Aborted,
}

pub(crate) async fn execute(
    request: PtyRequest,
    ctx: &ToolContext,
) -> Result<Outcome, PtyUnavailable> {
    let Session {
        task_id,
        completion,
        stop,
    } = start(&request, ctx).await?;
    if request.run_in_background {
        return Ok(Outcome::Started { task_id });
    }
    tokio::select! {
        received = completion => match received {
            Ok(Completion::Finished { exit, output: text }) => {
                Ok(Outcome::Finished {
                    exit,
                    output: text,
                })
            }
            Ok(Completion::Failed { reason, output: text }) => Ok(Outcome::Failed {
                reason,
                output: text,
            }),
            Ok(Completion::Cancelled) => Ok(Outcome::Aborted),
            // 监视任务没把结果送到（不该发生）：按中断收尾，别把调用挂死
            Err(_) => Ok(Outcome::Aborted),
        },
        _ = tokio::time::sleep(request.wait) => Ok(Outcome::StillRunning { task_id }),
        _ = ctx.env.cancel.cancelled() => {
            stop.stop().await;
            Ok(Outcome::Aborted)
        }
    }
}

// ─── 起会话 ────────────────────────────────────────────────────

struct Session {
    task_id: String,
    completion: tokio::sync::oneshot::Receiver<Completion>,
    stop: Arc<PtyStop>,
}

enum Completion {
    Finished { exit: Option<i32>, output: String },
    Failed { reason: String, output: String },
    Cancelled,
}

/// 起进程、登记任务、挂上监视。主端活到子进程退出，再由工作线程主动关闭。
async fn start(request: &PtyRequest, ctx: &ToolContext) -> Result<Session, PtyUnavailable> {
    #[cfg(test)]
    if FORCE_UNAVAILABLE.load(std::sync::atomic::Ordering::SeqCst) {
        return Err(PtyUnavailable("测试强制降级".to_string()));
    }
    let (program, args) = shell::current().program_and_args_for_pty(&request.command);
    let workdir = request.workdir.clone();
    // 开 pty + 起进程是阻塞调用：放线程池，别占 tokio worker
    let opened = tokio::task::spawn_blocking(move || open(program, args, workdir))
        .await
        .map_err(|error| PtyUnavailable(format!("pty 线程没起来：{error}")))??;
    let Opened {
        master,
        mut child,
        reader,
        writer,
    } = opened;

    let output: Arc<Mutex<Terminal>> = Arc::new(Mutex::new(Terminal::default()));
    let stop = Arc::new(PtyStop {
        killer: Mutex::new(child.clone_killer()),
        cancelled: AtomicBool::new(false),
    });
    let guard = ctx.resources.tasks.clone().spawn(TaskSpawn {
        agent_id: ctx.ident.agent_id.clone(),
        kind: TaskKind::background_command(),
        summary: format!("pty: {}", request.command),
        output: Some({
            let stream = output.clone();
            Arc::new(move |_id: &str| {
                Arc::new(PtyOutput {
                    stream: stream.clone(),
                }) as Arc<dyn TaskOutputSource>
            })
        }),
        stop: Some(stop.clone() as Arc<dyn TaskStop>),
    });
    let task_id = guard.id.clone();
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    let inputs = request.inputs.clone();
    let command = request.command.clone();
    let stream = output.clone();
    let registry = ctx.resources.tasks.clone();
    let worker_task_id = task_id.clone();
    let thread_task_id = task_id.clone();
    let thread_stop = stop.clone();
    // 这不是一段短 blocking 工作，而是随子进程存活的后台生命周期。
    // Tokio 的 blocking pool 在 Runtime 收尾时会等待任务结束；PTY 读端又
    // 可能晚于进程退出才得到 EOF，两者叠在一起会让命令和测试进程都吊死。
    // 独立原生线程只在进程退出后产出终态，Runtime 不必替它守灵。
    let worker = std::thread::Builder::new()
        .name(format!("wem-pty-{thread_task_id}"))
        .spawn(move || {
            // 输入与读取各占一个线程：写预设应答时进程可能同时在写输出，pty
            // 缓冲只有几 KB，留在同一线程会互相等死。
            let writer = Arc::new(Mutex::new(writer));
            let feeder_writer = writer.clone();
            let _feeder = std::thread::Builder::new()
                .name(format!("wem-pty-input-{thread_task_id}"))
                .spawn(move || {
                    let mut writer = feeder_writer
                        .lock()
                        .unwrap_or_else(|error| error.into_inner());
                    for input in inputs {
                        if writer.write_all(input.as_bytes()).is_err() {
                            return;
                        }
                        // 回车键（\r）才是终端里的「输入一行」；\n 在原始模式下
                        // 只是控制符
                        let _ = writer.write_all(b"\r");
                        let _ = writer.flush();
                    }
                });

            // 主端不交给读线程：进程退出后外层要主动关闭 ConPTY；把关闭
            // 动作留到 EOF 之后会形成「等 EOF 才关、不关就永远没有 EOF」
            // 的循环。读线程只负责尽快交出已有字节。
            let pump_stream = stream.clone();
            let terminal_writer = writer.clone();
            let (drained_tx, drained_rx) = std::sync::mpsc::sync_channel(1);
            let _pump = std::thread::Builder::new()
                .name(format!("wem-pty-output-{thread_task_id}"))
                .spawn(move || {
                    let mut reader = reader;
                    let mut cleaner = TerminalCleaner::default();
                    let mut queries = TerminalQueries::default();
                    let mut buffer = [0u8; 8192];
                    loop {
                        match reader.read(&mut buffer) {
                            Ok(0) | Err(_) => break,
                            Ok(read) => {
                                for _ in 0..queries.push(&buffer[..read]) {
                                    let mut writer = terminal_writer
                                        .lock()
                                        .unwrap_or_else(|error| error.into_inner());
                                    let _ = writer.write_all(CURSOR_POSITION_REPORT);
                                    let _ = writer.flush();
                                }
                                append(&pump_stream, cleaner.push(&buffer[..read]));
                            }
                        }
                    }
                    let _ = drained_tx.send(());
                });

            // 进程退出是终态的唯一主信号。关闭主端促使 ConPTY 关闭输出写端；
            // 读线程只争取一个有界窗口，拿不到 EOF 也不能绑住任务状态。
            let waited = child.wait();
            drop(master);
            // 输入端的 EOF 会被终端程序当作 Ctrl+C；只有进程已经退出后
            // 才能关闭它。读线程在关闭主端后也会很快结束。
            drop(writer);
            let _ = drained_rx.recv_timeout(OUTPUT_DRAIN_TIMEOUT);

            if thread_stop.is_cancelled() {
                done_tx.send(Completion::Cancelled).ok();
                guard.settle(TaskStatus::Cancelled);
                return;
            }

            let output = text_of(&stream);
            let (completion, status, notice) = match waited {
                Ok(status) => {
                    let exit = Some(status.exit_code() as i32);
                    (
                        Completion::Finished {
                            exit,
                            output: output.clone(),
                        },
                        TaskStatus::Done { exit },
                        completion_notice(&command, exit, &output),
                    )
                }
                Err(error) => {
                    let reason = format!("wait failed: {error}");
                    (
                        Completion::Failed {
                            reason: reason.clone(),
                            output: output.clone(),
                        },
                        TaskStatus::Failed(TaskFailureReason::command(reason.clone())),
                        format!("Background task failed (pty): {command}\n\nReason:\n{reason}"),
                    )
                }
            };
            // 前台已把结果收走（接收端还在）就不发完成通知——与普通路径
            // 同一条纪律
            if done_tx.send(completion).is_ok() {
                guard.settle(status);
            } else {
                guard.finish(status, notice);
            }
        });
    if let Err(error) = worker {
        registry.remove_task(&worker_task_id);
        return Err(PtyUnavailable(format!("pty 工作线程没起来：{error}")));
    }
    Ok(Session {
        task_id,
        completion: done_rx,
        stop,
    })
}

struct Opened {
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    reader: Box<dyn Read + Send>,
    writer: Box<dyn Write + Send>,
}

/// 开一对 pty 并在从端起进程。pty 尺寸给足（宽 200 列）：终端程序会按列宽
/// 折行，模型看到的是终端排版，窄了会把长行切碎
fn open(program: String, args: Vec<String>, workdir: PathBuf) -> Result<Opened, PtyUnavailable> {
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 200,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|error| PtyUnavailable(format!("openpty 失败：{error}")))?;
    let mut command = CommandBuilder::new(program);
    command.args(args);
    command.cwd(workdir);
    let child = pair
        .slave
        .spawn_command(command)
        .map_err(|error| PtyUnavailable(format!("起进程失败：{error}")))?;
    let reader = pair
        .master
        .try_clone_reader()
        .map_err(|error| PtyUnavailable(format!("取读端失败：{error}")))?;
    let writer = pair
        .master
        .take_writer()
        .map_err(|error| PtyUnavailable(format!("取写端失败：{error}")))?;
    // 从端关掉：主端要等最后一份从端关闭才报 EOF，留着就永远读不完
    drop(pair.slave);
    Ok(Opened {
        master: pair.master,
        child,
        reader,
        writer,
    })
}

fn completion_notice(command: &str, exit: Option<i32>, output: &str) -> String {
    let tail: String = {
        let chars: Vec<char> = output.chars().collect();
        let start = chars.len().saturating_sub(4_000);
        chars[start..].iter().collect()
    };
    let code = exit
        .map(|code| code.to_string())
        .unwrap_or_else(|| "unknown".to_string());
    format!("后台任务完成（pty，exit {code}）：{command}\n\n输出尾部：\n{tail}")
}

// ─── 共享输出与停止 ────────────────────────────────────────────

/// 已清洗的输出 + 最后一次产出的时刻
#[derive(Default)]
struct Terminal {
    text: String,
    last_at: Option<SystemTime>,
}

fn append(stream: &Arc<Mutex<Terminal>>, text: String) {
    if text.is_empty() {
        return;
    }
    let mut terminal = stream.lock().unwrap_or_else(|error| error.into_inner());
    terminal.text.push_str(&text);
    terminal.last_at = Some(SystemTime::now());
}

fn text_of(stream: &Arc<Mutex<Terminal>>) -> String {
    stream
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .text
        .clone()
}

/// task_output 的读法：清洗后的文本按字符续读（与 FileOutput 同一套 offset 语义）
struct PtyOutput {
    stream: Arc<Mutex<Terminal>>,
}

#[async_trait]
impl TaskOutputSource for PtyOutput {
    async fn read(&self, offset: Option<usize>) -> Option<String> {
        let text = {
            let terminal = self
                .stream
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            match offset {
                None => terminal.text.clone(),
                Some(skip) => terminal.text.chars().skip(skip).collect(),
            }
        };
        (!text.is_empty()).then_some(text)
    }

    async fn last_output_at(&self) -> Option<SystemTime> {
        self.stream
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .last_at
    }
}

/// task_terminate 的停法：先记下取消事实，再杀 pty 子进程。进程退出后
/// 工作线程据此落 Cancelled，不会把一次主动终止写成正常完成。
struct PtyStop {
    killer: Mutex<Box<dyn portable_pty::ChildKiller + Send + Sync>>,
    cancelled: AtomicBool,
}

impl PtyStop {
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

#[async_trait]
impl TaskStop for PtyStop {
    async fn stop(&self) -> bool {
        self.cancelled.store(true, Ordering::Release);
        let mut killer = self
            .killer
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        killer.kill().is_ok()
    }
}

// ─── 终端协议与流清洗 ──────────────────────────────────────────

/// ConPTY 会先向宿主查询光标位置，拿到回复后才继续启动程序。只清理
/// 查询而不回复，会让程序在启动握手处一直等；关闭输入又会变成 Ctrl+C。
#[derive(Default)]
struct TerminalQueries {
    tail: Vec<u8>,
}

impl TerminalQueries {
    fn push(&mut self, chunk: &[u8]) -> usize {
        self.tail.extend_from_slice(chunk);
        let mut search_from = 0;
        let mut consumed = 0;
        let mut responses = 0;
        while let Some(relative) = self.tail[search_from..]
            .windows(CURSOR_POSITION_QUERY.len())
            .position(|window| window == CURSOR_POSITION_QUERY)
        {
            let end = search_from + relative + CURSOR_POSITION_QUERY.len();
            consumed = end;
            search_from = end;
            responses += 1;
        }
        if consumed > 0 {
            self.tail.drain(..consumed);
        }
        let keep = CURSOR_POSITION_QUERY.len().saturating_sub(1);
        if self.tail.len() > keep {
            let discard = self.tail.len() - keep;
            self.tail.drain(..discard);
        }
        responses
    }
}

/// 把终端流洗成纯文本：ANSI 转义（CSI / OSC / 其余两字节序列）整段丢掉，
/// C0/C1/DEL 控制符丢掉（制表符留着——它是排版而不是控制），CRLF 与单独的
/// CR 都归一成 LF。
///
/// 分块读到的东西会切断转义序列，也会切断多字节字符：状态机跨块保留，
/// 半截 UTF-8 尾巴留到下一块，不许把字符读坏
#[derive(Default)]
struct TerminalCleaner {
    /// 上一块末尾不完整的 UTF-8 尾部
    pending: Vec<u8>,
    mode: Mode,
    /// 上一个字符是 CR：紧跟的 LF 属于同一个换行
    after_cr: bool,
    out: String,
}

#[derive(Default, PartialEq)]
enum Mode {
    #[default]
    Normal,
    /// 刚读到 ESC
    Escape,
    /// CSI：参数与中间字节，直到 0x40..=0x7E 的终止字节
    Csi,
    /// OSC：内容直到 BEL 或 ESC \
    Osc,
    /// OSC 内容里读到 ESC，等一个反斜杠
    OscEscape,
}

impl TerminalCleaner {
    fn push(&mut self, chunk: &[u8]) -> String {
        let mut bytes = std::mem::take(&mut self.pending);
        bytes.extend_from_slice(chunk);
        let (text, consumed) = decode_prefix(&bytes);
        self.pending = bytes[consumed..].to_vec();
        self.out.clear();
        for ch in text.chars() {
            self.feed(ch);
        }
        std::mem::take(&mut self.out)
    }

    fn feed(&mut self, ch: char) {
        match self.mode {
            Mode::Normal => {
                let was_cr = self.after_cr;
                self.after_cr = false;
                match ch {
                    '\u{1b}' => self.mode = Mode::Escape,
                    '\r' => {
                        self.out.push('\n');
                        self.after_cr = true;
                    }
                    '\n' => {
                        if !was_cr {
                            self.out.push('\n');
                        }
                    }
                    '\t' => self.out.push('\t'),
                    // C0（含 DEL）、C1 一律丢：它们是终端控制，不是内容
                    control if control.is_control() => {}
                    ch => self.out.push(ch),
                }
            }
            Mode::Escape => match ch {
                '[' => self.mode = Mode::Csi,
                ']' => self.mode = Mode::Osc,
                _ => self.mode = Mode::Normal,
            },
            Mode::Csi => {
                if ('\u{40}'..='\u{7e}').contains(&ch) {
                    self.mode = Mode::Normal;
                }
            }
            Mode::Osc => match ch {
                '\u{7}' => self.mode = Mode::Normal,
                '\u{1b}' => self.mode = Mode::OscEscape,
                _ => {}
            },
            Mode::OscEscape => match ch {
                '\\' => self.mode = Mode::Normal,
                // 裸 ESC 不终止 OSC，回到内容态继续找
                _ => self.mode = Mode::Osc,
            },
        }
    }
}

/// 按 UTF-8 边界切出发得出去的部分，返回（文本，已消费字节数）
fn decode_prefix(bytes: &[u8]) -> (String, usize) {
    match std::str::from_utf8(bytes) {
        Ok(text) => (text.to_string(), bytes.len()),
        Err(error) => {
            let valid = error.valid_up_to();
            (String::from_utf8_lossy(&bytes[..valid]).into_owned(), valid)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean(chunks: &[&str]) -> String {
        let mut cleaner = TerminalCleaner::default();
        let mut out = String::new();
        for chunk in chunks {
            out.push_str(&cleaner.push(chunk.as_bytes()));
        }
        out
    }

    #[test]
    fn cursor_queries_are_found_across_chunks() {
        let mut queries = TerminalQueries::default();
        assert_eq!(queries.push(b"\x1b[6"), 0);
        assert_eq!(queries.push(b"n"), 1);
        assert_eq!(queries.push(b"\x1b[6n\x1b[6n"), 2);
    }

    /// 颜色与光标控制不留在结果里：CSI 整段丢掉，正常文字原样留下
    #[test]
    fn csi_sequences_are_stripped() {
        assert_eq!(clean(&["\u{1b}[32mgreen\u{1b}[0m text"]), "green text");
        assert_eq!(clean(&["\u{1b}[2J\u{1b}[H"]), "");
    }

    /// OSC（终端标题、超链接）整段丢掉，BEL 与 ESC \ 两种终止符都认
    #[test]
    fn osc_sequences_are_stripped() {
        assert_eq!(clean(&["\u{1b}]0;title\u{7}kept"]), "kept");
        assert_eq!(clean(&["\u{1b}]8;;http://x\u{1b}\\link"]), "link");
    }

    /// 终端换行是 CRLF：归一成 LF；单独的 CR（回到行首）也当换行
    #[test]
    fn carriage_returns_become_newlines() {
        assert_eq!(clean(&["a\r\nb"]), "a\nb");
        assert_eq!(clean(&["a\rb"]), "a\nb");
    }

    /// 控制符丢掉，制表符留着（排版），中文不被削
    #[test]
    fn control_characters_are_dropped_and_text_survives() {
        assert_eq!(clean(&["a\u{7}b\u{0}c\tD"]), "abc\tD");
        assert_eq!(clean(&["中文\u{1b}[1m粗体"]), "中文粗体");
    }

    /// 转义序列与多字节字符都可能被块边界切断：状态跨块保留
    #[test]
    fn sequences_split_across_chunks_still_parse() {
        assert_eq!(clean(&["\u{1b}[3", "2mred"]), "red");
        assert_eq!(clean(&["中", "文"]), "中文");
        // 半个字不能当成坏字符吐出来
        let bytes = "字".as_bytes();
        let mut cleaner = TerminalCleaner::default();
        let head = cleaner.push(&bytes[..2]);
        let tail = cleaner.push(&bytes[2..]);
        assert_eq!(format!("{head}{tail}"), "字");
    }
}
