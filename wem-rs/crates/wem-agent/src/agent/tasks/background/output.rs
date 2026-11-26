//! 输出聚合与增量落盘 — 两条管道汇成时间序，运行中即可被读
//!
//! 完整输出持续写 sessions/<sid>/agents/<agent_id>/tools/bg-<id>.txt，内存
//! 只保尾部。前台等待期内不落盘（快速完成的命令不产生输出文件）；等待者
//! 放弃后由有界内存快照一次性补齐，从这时起读侧（task_output）就能读到
//! 已产出部分。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;

use tokio::io::AsyncWriteExt as _;
use tokio::sync::Mutex as AsyncMutex;

use super::handoff::ForegroundHandoff;

/// 单个任务在内存里保留的每个输出流上限。完整输出持续写文件，内存只保尾部。
const OUTPUT_MEMORY_LIMIT: usize = 2 * 1024 * 1024;

/// 输出来自哪条管道
#[derive(Clone, Copy)]
pub(super) enum StreamTag {
    Stdout,
    Stderr,
}

/// 后台命令的输出聚合态：两条管道的字节流汇成时间序全文（chrono，
/// 落盘内容——真实交织顺序），并各留分流副本（前台回传按 stdout/stderr
/// 分段用）。落盘是增量的：任务运行中 task_output 就能读到已产出部分。
/// 字节进字节出——不在块边界做 UTF-8 解码（切在多字节字符中间也不损坏，
/// 文本视图在快照/读取时统一 lossy 转换）
pub(super) struct OutputState {
    path: PathBuf,
    sink: OutputSink,
    /// 已开始落盘（打开追加句柄、补写历史字节）；运行期保持打开。
    streaming: bool,
    file: Option<tokio::fs::File>,
    pub(super) write_error: Option<String>,
    /// 终态已封闭：迟到管道块只被忽略，不再重建或改写文件。
    closed: bool,
}

/// 仅保存有界内存投影；文件 I/O 状态由外层 OutputState 管理。
struct OutputSink {
    chrono: BoundedBytes,
    stdout: BoundedBytes,
    stderr: BoundedBytes,
}

#[derive(Default)]
struct BoundedBytes {
    /// 从队首淘汰最旧字节，避免高输出时反复搬移整个 2 MiB 缓冲。
    data: VecDeque<u8>,
    dropped: usize,
}

impl BoundedBytes {
    fn push(&mut self, bytes: &[u8]) {
        self.data.extend(bytes.iter().copied());
        if self.data.len() <= OUTPUT_MEMORY_LIMIT {
            return;
        }
        let drop = self.data.len() - OUTPUT_MEMORY_LIMIT;
        self.data.drain(..drop);
        self.dropped = self.dropped.saturating_add(drop);
    }

    fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    fn to_vec(&self) -> Vec<u8> {
        self.data.iter().copied().collect()
    }

    fn text(&self) -> String {
        let mut text = String::new();
        if self.dropped > 0 {
            text.push_str(&format!(
                "[... {} earlier output bytes omitted ...]\n",
                self.dropped
            ));
        }
        text.push_str(&String::from_utf8_lossy(&self.to_vec()));
        text
    }
}

impl OutputSink {
    fn new() -> Self {
        Self {
            chrono: BoundedBytes::default(),
            stdout: BoundedBytes::default(),
            stderr: BoundedBytes::default(),
        }
    }

    /// 一块输出到达：只推进有界内存投影。
    fn push(&mut self, tag: StreamTag, bytes: &[u8]) {
        self.chrono.push(bytes);
        match tag {
            StreamTag::Stdout => {
                self.stdout.push(bytes);
            }
            StreamTag::Stderr => {
                self.stderr.push(bytes);
            }
        }
    }

    /// 终态说明（失败原因 / 终止标记）：只进时间序文件，不进分流副本
    ///（前台回传不该看到系统文字）；已有部分输出时换行隔开。
    fn notice_bytes(&self, text: &str) -> Vec<u8> {
        let mut notice = Vec::with_capacity(text.len() + 2);
        if !self.chrono.is_empty() {
            notice.push(b'\n');
        }
        notice.extend_from_slice(text.as_bytes());
        notice.push(b'\n');
        notice
    }

    fn push_notice_bytes(&mut self, notice: &[u8]) {
        self.chrono.push(notice);
    }

    fn chrono_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.chrono.data.len() + 64);
        if self.chrono.dropped > 0 {
            bytes.extend_from_slice(
                format!(
                    "[... {} earlier output bytes omitted ...]\n",
                    self.chrono.dropped
                )
                .as_bytes(),
            );
        }
        bytes.extend(self.chrono.data.iter().copied());
        bytes
    }

    /// 时间序全文的尾部 max_chars 个字符（完成通知用）。按最坏 4 字节/字符
    /// 从尾部粗切再对齐 UTF-8 边界——不整段物化
    fn tail_text(&self, max_chars: usize) -> String {
        let len = self.chrono.data.len();
        let mut start = len.saturating_sub(max_chars * 4);
        let mut tail = self
            .chrono
            .data
            .iter()
            .skip(start)
            .copied()
            .collect::<Vec<_>>();
        // 切点落在多字节字符中间时前移到字符边界（跳过续字节）
        while start < len && tail.first().is_some_and(|byte| byte & 0xC0 == 0x80) {
            tail.remove(0);
            start += 1;
        }
        let mut text = String::new();
        if self.chrono.dropped > 0 {
            text.push_str(&format!(
                "[... {} earlier output bytes omitted ...]\n",
                self.chrono.dropped
            ));
        }
        text.push_str(&tail_chars(&String::from_utf8_lossy(&tail), max_chars));
        text
    }

    /// stdout 全文（lossy；前台回传按流分段用）
    fn stdout_text(&self) -> String {
        self.stdout.text()
    }

    /// stderr 全文（lossy；前台回传按流分段用）
    fn stderr_text(&self) -> String {
        self.stderr.text()
    }
}

impl OutputState {
    pub(super) fn new(path: PathBuf) -> Self {
        Self {
            path,
            sink: OutputSink::new(),
            streaming: false,
            file: None,
            write_error: None,
            closed: false,
        }
    }

    /// 两块输出可能从 stdout/stderr 并发到达；异步锁同时保护内存账目和
    /// 文件追加顺序，保证文件就是到达顺序。
    async fn push(&mut self, tag: StreamTag, bytes: &[u8], should_stream: bool) {
        if self.closed {
            return;
        }
        let was_streaming = self.streaming;
        self.sink.push(tag, bytes);
        if was_streaming {
            self.write(bytes).await;
        } else if should_stream {
            // 首次开始落盘时写入当前有界快照；本次 bytes 已在其中。
            self.ensure_streaming().await;
        }
    }

    pub(super) async fn push_notice(&mut self, text: &str) {
        if self.closed {
            return;
        }
        let notice = self.sink.notice_bytes(text);
        self.sink.push_notice_bytes(&notice);
        if self.streaming {
            self.write(&notice).await;
        } else {
            self.ensure_streaming().await;
        }
    }

    /// 开始（或确认）落盘：建目录、开追加句柄、补写历史字节。幂等。
    /// 首次失败后锁存错误，避免每个输出块重复尝试同一故障。
    pub(super) async fn ensure_streaming(&mut self) {
        if self.closed || self.streaming || self.write_error.is_some() {
            return;
        }
        if let Some(parent) = self.path.parent()
            && let Err(e) = tokio::fs::create_dir_all(parent).await
        {
            tracing::warn!("后台任务输出目录创建失败: {e}");
            self.write_error = Some(format!("创建输出目录失败: {e}"));
            return;
        }
        let mut file = match tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .await
        {
            Ok(file) => file,
            Err(e) => {
                tracing::warn!("后台任务输出文件打开失败: {e}");
                self.write_error = Some(format!("打开输出文件失败: {e}"));
                return;
            }
        };
        let pending = self.sink.chrono_bytes();
        if let Err(e) = file.write_all(&pending).await {
            tracing::warn!("后台任务输出落盘失败: {e}");
            self.write_error = Some(format!("写入输出文件失败: {e}"));
            return;
        }
        self.file = Some(file);
        self.streaming = true;
    }

    async fn write(&mut self, bytes: &[u8]) {
        if self.closed || self.write_error.is_some() {
            return;
        }
        let result = match self.file.as_mut() {
            Some(file) => file.write_all(bytes).await,
            None => return,
        };
        if let Err(e) = result {
            tracing::warn!("后台任务输出落盘失败: {e}");
            self.file = None;
            self.streaming = false;
            self.write_error = Some(format!("写入输出文件失败: {e}"));
        }
    }

    async fn flush(&mut self) {
        let result = match self.file.as_mut() {
            Some(file) => file.flush().await,
            None => return,
        };
        if let Err(e) = result {
            tracing::warn!("后台任务输出刷新失败: {e}");
            self.file = None;
            self.streaming = false;
            self.write_error = Some(format!("刷新输出文件失败: {e}"));
        }
    }

    /// 终态封闭 writer：刷新并释放句柄，迟到管道块只被忽略，不再改写文件。
    pub(super) async fn close(&mut self) {
        self.flush().await;
        self.file = None;
        self.streaming = false;
        self.closed = true;
    }

    #[cfg(test)]
    async fn remove_file(&mut self) {
        self.close().await;
        let _ = tokio::fs::remove_file(&self.path).await;
    }

    pub(super) fn tail_text(&self, max_chars: usize) -> String {
        self.sink.tail_text(max_chars)
    }

    pub(super) fn stdout_text(&self) -> String {
        self.sink.stdout_text()
    }

    pub(super) fn stderr_text(&self) -> String {
        self.sink.stderr_text()
    }

    /// 进度视图：自上次报告后有新增输出时，返回最后 tail_chars 个字符的尾部
    /// 并把进度推进一步；没有新增则返回 None（空报告只是噪音）。
    /// 长度取有界内存投影的累计接收量（含已淘汰的头部），所以长任务的
    /// 「有没有在长」在两兆上限之后依然判得出。尾部截多长由调用方定：
    /// 那是通知文案的排版，不是输出聚合的事实
    pub(super) fn progress_if_new(&self, seen: &mut usize, tail_chars: usize) -> Option<String> {
        let total = self.sink.chrono.dropped + self.sink.chrono.data.len();
        if total <= *seen {
            return None;
        }
        *seen = total;
        Some(self.sink.tail_text(tail_chars))
    }
}

/// 读一条管道到 EOF，字节块推进聚合态。前台任务在转后台后的第一个
/// 字节块到达时补开落盘（等待期内的字节由 ensure 一次性补写）。
/// 写入使用 tokio::fs，等待磁盘完成期间不会占用 tokio worker。
pub(super) async fn drain_pipe<R: tokio::io::AsyncRead + Unpin>(
    mut pipe: R,
    tag: StreamTag,
    output: Arc<AsyncMutex<OutputState>>,
    handoff: Option<Arc<ForegroundHandoff>>,
) {
    use tokio::io::AsyncReadExt;
    let mut buf = [0u8; 8192];
    loop {
        match pipe.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let should_stream = handoff
                    .as_ref()
                    .is_none_or(|handoff| handoff.is_background());
                output
                    .lock()
                    .await
                    .push(tag, &buf[..n], should_stream)
                    .await;
            }
        }
    }
}

/// 等两条管道的读取任务读到 EOF，最多等 limit。返回 true = 超时：还有写端
/// 被别的进程攥着（命令派生的孙进程继承了 stdout/stderr），EOF 不会到来了。
///
/// 两个读取任务共用一个截止时刻而不是各等一轮——它们本来就是并发跑的，
/// 按条数乘上限会让收尾时间随管道数翻倍。超时的那一对直接中止：丢弃句柄
/// 只是脱管，读取任务会一直挂在管道上，把字节写进已封闭的聚合态
pub(super) async fn drain_to_end(
    readers: &mut [tokio::task::JoinHandle<()>; 2],
    limit: std::time::Duration,
) -> bool {
    let deadline = tokio::time::Instant::now() + limit;
    for reader in readers.iter_mut() {
        if tokio::time::timeout_at(deadline, reader).await.is_err() {
            for reader in readers.iter_mut() {
                reader.abort();
            }
            return true;
        }
    }
    false
}

/// 后台任务输出落会话数据目录（与工具超大输出落盘同一处，重启后路径仍有效）
pub(super) fn output_path_for(session_id: &str, agent_id: &str, id: &str) -> PathBuf {
    wem_protocol::paths::session_dir(session_id)
        .join("agents")
        .join(agent_id)
        .join("tools")
        .join(format!("bg-{id}.txt"))
}

/// 取字符串尾部（UTF-8 边界安全）
fn tail_chars(s: &str, max: usize) -> String {
    let count = s.chars().count();
    if count <= max {
        return s.to_string();
    }
    s.chars().skip(count - max).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_chars_takes_end_multibyte_safe() {
        assert_eq!(tail_chars("abc", 5), "abc");
        let s = "αβγδε".repeat(10);
        let tail = tail_chars(&s, 3);
        assert_eq!(tail.chars().count(), 3);
        assert!(s.ends_with(&tail));
    }

    /// 进度视图的规矩：没新增输出就什么都不报（免得每拍刷一条「无输出」），
    /// 有新增才给尾部；尾部多长由调用方定
    #[tokio::test]
    async fn progress_reports_only_when_output_grows() {
        let dir = std::env::temp_dir().join(format!("wem-progress-{}", uuid::Uuid::new_v4()));
        let mut output = OutputState::new(dir.join("out.txt"));
        let mut seen = 0usize;
        let tail_chars = 10;

        assert_eq!(
            output.progress_if_new(&mut seen, tail_chars),
            None,
            "还没有输出就不报"
        );
        output.push(StreamTag::Stdout, b"step 1 ok\n", false).await;
        assert_eq!(
            output.progress_if_new(&mut seen, tail_chars).as_deref(),
            Some("step 1 ok\n")
        );
        assert_eq!(
            output.progress_if_new(&mut seen, tail_chars),
            None,
            "同一份输出不重复报"
        );

        let long = "x".repeat(tail_chars + 50);
        output.push(StreamTag::Stdout, long.as_bytes(), false).await;
        let tail = output
            .progress_if_new(&mut seen, tail_chars)
            .expect("有新输出就该报");
        assert_eq!(tail.chars().count(), tail_chars);
        assert!(tail.chars().all(|ch| ch == 'x'), "{tail}");

        output.remove_file().await;
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    /// OutputState 账目：时间序与分流各自记账、终态说明不进分流、
    /// ensure 幂等（重复调用不重复写）
    #[tokio::test]
    async fn output_sink_keeps_streams_and_notice_separate() {
        let dir = std::env::temp_dir().join(format!("wem-sink-{}", uuid::Uuid::new_v4()));
        let path = dir.join("out.txt");
        let mut output = OutputState::new(path.clone());

        // 未落盘阶段也能先聚合（前台等待期）
        output.push(StreamTag::Stdout, b"out-1 ", false).await;
        output.push(StreamTag::Stderr, b"err-1 ", false).await;
        output.ensure_streaming().await; // 补写历史字节
        output.push(StreamTag::Stdout, b"out-2", true).await;
        output.push_notice("terminated by user").await;
        output.flush().await;

        let file = tokio::fs::read_to_string(&path)
            .await
            .expect("文件应已写出");
        assert_eq!(file, "out-1 err-1 out-2\nterminated by user\n");
        assert_eq!(output.sink.stdout.to_vec(), b"out-1 out-2");
        assert_eq!(output.sink.stderr.to_vec(), b"err-1 ");

        // 幂等：重复 ensure 不产生重复内容
        output.ensure_streaming().await;
        assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), file);
        output.remove_file().await;
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }

    /// 排空的上限：还没到 EOF 的读取任务在到点时被中止，调用方拿到「超时」
    /// 这个事实；已经读完的那条不影响判定
    #[tokio::test]
    async fn drain_to_end_reports_timeout_and_aborts_readers() {
        let finished = tokio::spawn(async {});
        let stuck = tokio::spawn(std::future::pending::<()>());
        let mut readers = [finished, stuck];

        assert!(
            drain_to_end(&mut readers, std::time::Duration::from_millis(20)).await,
            "还有写端被攥着就是超时"
        );
        // 中止是异步生效的：句柄还能 await 到 Cancelled，说明任务真的收掉了，
        // 不是被脱管丢在后台（脱管的那条会一直挂着，这里的上限就会撞上）
        let cancelled = tokio::time::timeout(std::time::Duration::from_secs(5), &mut readers[1])
            .await
            .expect("中止的读取任务应尽快结束，而不是脱管挂着");
        assert!(
            cancelled
                .expect_err("被中止的读取任务不会正常完成")
                .is_cancelled(),
            "超时的读取任务要被中止"
        );

        // 对照组：两条都读完时不报超时
        let mut done = [tokio::spawn(async {}), tokio::spawn(async {})];
        assert!(!drain_to_end(&mut done, std::time::Duration::from_millis(20)).await);
    }
}
