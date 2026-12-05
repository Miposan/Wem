//! BackgroundOutput — 输出聚合与增量落盘：两条管道汇成时间序，运行中即可被读
//!
//! 完整输出持续经 OutputStore 落盘（写哪、怎么写由实现定），内存只保尾部。
//! 前台等待期内不落盘（快速完成的
//! 命令不产生输出文件）；等待者放弃后由有界内存快照一次性补齐，从这时起读侧
//!（task_output）就能读到已产出部分。进模型的文本视图（前台回传、通知尾部、
//! 进度尾部）经业务注入的清洗函数洗掉终端转义；落盘文件是原始字节——人回看
//! 日志要的是原文。
//!
//! 顺序保证「通知发出即可读到」：进度通知与完成通知里的尾部只在字节落盘之后
//! 才发出（写盘在锁内完成，见 write_to_disk），读侧拿到通知再去读文件不会读到
//! 通知之前的状态。

use std::collections::VecDeque;
use std::sync::Arc;

use tokio::sync::Mutex as AsyncMutex;

use super::handoff::BackgroundHandoff;

/// 单个作业在内存里保留的每个输出流上限。完整输出持续写文件，内存只保尾部。
const OUTPUT_MEMORY_LIMIT: usize = 2 * 1024 * 1024;

/// 输出来自哪条管道
#[derive(Clone, Copy)]
pub enum OutputStream {
    Stdout,
    Stderr,
}

/// 文本视图的清洗：洗掉终端转义（颜色码、标题设置）。怎么洗是业务的手艺
///（shell 的 TerminalCleaner），内核只要「进模型的是纯文本」
pub type OutputCleaner = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// 输出落盘出口：框架只交出「这份作业的输出字节」，怎么写、写哪由实现定
///（一个实例对应一份作业，实现可以持句柄）。失败返回的文本进终态通知的
/// 「输出持久化失败」说明——措辞由实现定，是产品的话
#[async_trait::async_trait]
pub trait OutputStore: Send + Sync {
    /// 开始落盘：补写到此为止的历史字节；返回即落盘
    async fn open(&self, initial: &[u8]) -> Result<(), String>;
    /// 追加一块；返回即落盘（「通知发出即可读到」靠这一步）
    async fn append(&self, bytes: &[u8]) -> Result<(), String>;
    /// 终态封闭：刷新并释放；刷新失败返回原因
    async fn close(&self) -> Result<(), String>;
}

/// 作业的输出聚合态：两条管道的字节流汇成时间序全文（chrono，
/// 落盘内容——真实交织顺序），并各留分流副本（前台回传按 stdout/stderr
/// 分段用）。落盘是增量的：作业运行中 task_output 就能读到已产出部分。
/// 字节进字节出——不在块边界做 UTF-8 解码（切在多字节字符中间也不损坏，
/// 文本视图在快照/读取时统一 lossy 转换并洗掉终端转义；落盘走 chrono_bytes，
/// 是原始字节）
pub struct BackgroundOutput {
    store: Arc<dyn OutputStore>,
    sink: OutputSink,
    /// 已开始落盘（打开追加句柄、补写历史字节）；运行期保持打开。
    streaming: bool,
    /// 已确认写到磁盘的字节数（含已淘汰头部的占位说明）。进度通知的「有没有
    /// 新增」只看它——内存里收到、还没落盘的字节不算可报
    written: usize,
    pub write_error: Option<String>,
    /// 终态已封闭：迟到管道块只被忽略，不再重建或改写文件。
    closed: bool,
}

/// 仅保存有界内存投影；文件 I/O 状态由外层 BackgroundOutput 管理。
struct OutputSink {
    cleaner: OutputCleaner,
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

    fn text(&self, cleaner: &OutputCleaner) -> String {
        let mut text = String::new();
        if self.dropped > 0 {
            text.push_str(&format!(
                "[... {} earlier output bytes omitted ...]\n",
                self.dropped
            ));
        }
        text.push_str(&cleaner(&String::from_utf8_lossy(&self.to_vec())));
        text
    }
}

impl OutputSink {
    fn new(cleaner: OutputCleaner) -> Self {
        Self {
            cleaner,
            chrono: BoundedBytes::default(),
            stdout: BoundedBytes::default(),
            stderr: BoundedBytes::default(),
        }
    }

    /// 一块输出到达：只推进有界内存投影。
    fn push(&mut self, tag: OutputStream, bytes: &[u8]) {
        self.chrono.push(bytes);
        match tag {
            OutputStream::Stdout => {
                self.stdout.push(bytes);
            }
            OutputStream::Stderr => {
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
        text.push_str(&tail_chars(
            &(self.cleaner)(&String::from_utf8_lossy(&tail)),
            max_chars,
        ));
        text
    }

    /// stdout 全文（lossy；前台回传按流分段用）
    fn stdout_text(&self) -> String {
        self.stdout.text(&self.cleaner)
    }

    /// stderr 全文（lossy；前台回传按流分段用）
    fn stderr_text(&self) -> String {
        self.stderr.text(&self.cleaner)
    }
}

impl BackgroundOutput {
    pub(crate) fn new(store: Arc<dyn OutputStore>, cleaner: OutputCleaner) -> Self {
        Self {
            store,
            sink: OutputSink::new(cleaner),
            streaming: false,
            written: 0,
            write_error: None,
            closed: false,
        }
    }

    /// 两块输出可能从 stdout/stderr 并发到达；异步锁同时保护内存账目和
    /// 文件追加顺序，保证文件就是到达顺序。
    async fn push(&mut self, tag: OutputStream, bytes: &[u8], should_stream: bool) {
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

    pub(crate) async fn push_notice(&mut self, text: &str) {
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
    pub(crate) async fn ensure_streaming(&mut self) {
        if self.closed || self.streaming || self.write_error.is_some() {
            return;
        }
        let pending = self.sink.chrono_bytes();
        // 首次开始落盘时写入当前有界快照（失败说明由实现给，进终态通知）
        if let Err(error) = self.store.open(&pending).await {
            self.write_error = Some(error);
            return;
        }
        self.streaming = true;
        self.written = pending.len();
    }

    async fn write(&mut self, bytes: &[u8]) {
        if self.closed || self.write_error.is_some() {
            return;
        }
        if !self.streaming {
            return;
        }
        match self.store.append(bytes).await {
            Ok(()) => self.written += bytes.len(),
            Err(error) => {
                self.streaming = false;
                self.write_error = Some(error);
            }
        }
    }

    /// 终态封闭 writer：刷新并释放（实现的事），迟到管道块只被忽略。
    pub(crate) async fn close(&mut self) {
        if let Err(error) = self.store.close().await {
            self.write_error = Some(error);
        }
        self.streaming = false;
        self.closed = true;
    }

    pub(crate) fn tail_text(&self, max_chars: usize) -> String {
        self.sink.tail_text(max_chars)
    }

    pub(crate) fn stdout_text(&self) -> String {
        self.sink.stdout_text()
    }

    pub(crate) fn stderr_text(&self) -> String {
        self.sink.stderr_text()
    }

    /// 进度视图：自上次报告后有新字节**落到磁盘**时，返回最后 tail_chars 个
    /// 字符的尾部并把进度推进一步；没有新增、或写盘已失败，则返回 None
    ///（空报告只是噪音；写失败的留痕在 write_error，终态通知会说，进度不
    /// 假装有）。调用方拿到 Some 就能从文件读到这份尾部——报进度以落盘为前提。
    /// 尾部截多长由调用方定：那是通知文案的排版，不是输出聚合的事实
    fn progress_if_new(&self, seen: &mut usize, tail_chars: usize) -> Option<String> {
        if self.write_error.is_some() || self.written <= *seen {
            return None;
        }
        *seen = self.written;
        Some(self.sink.tail_text(tail_chars))
    }
}

/// 执行器往里写输出的通道：框架攒、按预算管、决定何时落盘。
/// 前台等待期内不落盘；等待者放弃（转后台）后，第一个字节块到达时补开落盘
#[derive(Clone)]
pub struct OutputChannel {
    output: Arc<AsyncMutex<BackgroundOutput>>,
    handoff: Option<Arc<BackgroundHandoff>>,
}

impl OutputChannel {
    /// 没有交接（显式后台）的作业从第一个字节块起就落盘
    pub fn new(
        store: Arc<dyn OutputStore>,
        cleaner: OutputCleaner,
        handoff: Option<Arc<BackgroundHandoff>>,
    ) -> Self {
        Self {
            output: Arc::new(AsyncMutex::new(BackgroundOutput::new(store, cleaner))),
            handoff,
        }
    }

    /// 聚合态的共享句柄（落定收尾要锁它：补写尾注、封闭）
    pub fn shared(&self) -> Arc<AsyncMutex<BackgroundOutput>> {
        self.output.clone()
    }

    /// 是否已转后台（等待者放弃；从这时起输出开始落盘可读）
    pub fn is_background(&self) -> bool {
        self.handoff
            .as_ref()
            .is_none_or(|handoff| handoff.is_background())
    }

    /// 一块输出到达：攒进有界内存；已转后台（或本就是后台作业）就顺带落盘
    pub async fn push(&self, stream: OutputStream, bytes: &[u8]) {
        let should_stream = self.is_background();
        self.output
            .lock()
            .await
            .push(stream, bytes, should_stream)
            .await;
    }

    /// 终态说明进时间序文件（失败原因 / 终止标记），不进分流副本
    pub async fn push_notice(&self, text: &str) {
        self.output.lock().await.push_notice(text).await;
    }

    /// 后台作业必须留下可读文件：转后台前的历史字节由有界内存快照补齐
    pub async fn ensure_streaming(&self) {
        self.output.lock().await.ensure_streaming().await;
    }

    /// 终态封闭：刷新并释放句柄，迟到的字节只被忽略
    pub async fn close(&self) {
        self.output.lock().await.close().await;
    }

    /// 时间序全文尾部（完成通知用）
    pub async fn tail_text(&self, max_chars: usize) -> String {
        self.output.lock().await.tail_text(max_chars)
    }

    /// 两条流的全文（前台回传按流分段用）
    pub async fn stream_texts(&self) -> (String, String) {
        let output = self.output.lock().await;
        (output.stdout_text(), output.stderr_text())
    }

    /// 进度视图：自上次报告后有新字节落到磁盘才给尾部（见 BackgroundOutput）
    pub async fn progress_if_new(&self, seen: &mut usize, tail_chars: usize) -> Option<String> {
        self.output.lock().await.progress_if_new(seen, tail_chars)
    }

    /// 写盘失败的留痕（终态通知会说）
    pub async fn write_error(&self) -> Option<String> {
        self.output.lock().await.write_error.clone()
    }
}

/// 读一条管道到 EOF，字节块推进聚合态。前台任务在转后台后的第一个
/// 字节块到达时补开落盘（等待期内的字节由 ensure 一次性补写）。
/// 写入使用 tokio::fs，等待磁盘完成期间不会占用 tokio worker。
pub async fn drain_pipe<R: tokio::io::AsyncRead + Unpin>(
    mut pipe: R,
    stream: OutputStream,
    channel: OutputChannel,
) {
    use tokio::io::AsyncReadExt;
    let mut buf = [0u8; 8192];
    loop {
        match pipe.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => channel.push(stream, &buf[..n]).await,
        }
    }
}

/// 等两条管道的读取任务读到 EOF，最多等 limit。返回 true = 超时：还有写端
/// 被别的进程攥着（命令派生的孙进程继承了 stdout/stderr），EOF 不会到来了。
///
/// 两个读取任务共用一个截止时刻而不是各等一轮——它们本来就是并发跑的，
/// 按条数乘上限会让收尾时间随管道数翻倍。超时的那一对直接中止：丢弃句柄
/// 只是脱管，读取任务会一直挂在管道上，把字节写进已封闭的聚合态
pub async fn drain_to_end(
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

    fn identity() -> OutputCleaner {
        Arc::new(|text: &str| text.to_string())
    }

    /// 记录型落盘出口：按交给它的顺序记字节（框架交了什么、何时交）
    #[derive(Default)]
    struct RecordingStore(std::sync::Mutex<Vec<u8>>);

    #[async_trait::async_trait]
    impl OutputStore for RecordingStore {
        async fn open(&self, initial: &[u8]) -> Result<(), String> {
            self.0.lock().unwrap().extend_from_slice(initial);
            Ok(())
        }

        async fn append(&self, bytes: &[u8]) -> Result<(), String> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(())
        }

        async fn close(&self) -> Result<(), String> {
            Ok(())
        }
    }

    impl RecordingStore {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
        }
    }

    /// 一开就失败的出口（实现给的原因原样进 write_error）
    struct FailingStore;

    #[async_trait::async_trait]
    impl OutputStore for FailingStore {
        async fn open(&self, _: &[u8]) -> Result<(), String> {
            Err("打开输出文件失败: test".into())
        }

        async fn append(&self, _: &[u8]) -> Result<(), String> {
            Ok(())
        }

        async fn close(&self) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn tail_chars_takes_end_multibyte_safe() {
        assert_eq!(tail_chars("abc", 5), "abc");
        let s = "αβγδε".repeat(10);
        let tail = tail_chars(&s, 3);
        assert_eq!(tail.chars().count(), 3);
        assert!(s.ends_with(&tail));
    }

    /// 进度视图的规矩：没新增输出就什么都不报（免得每拍刷一条「无输出」），
    /// 有新增落盘才给尾部；尾部多长由调用方定
    #[tokio::test]
    async fn progress_reports_only_when_output_grows() {
        let store = Arc::new(RecordingStore::default());
        let mut output = BackgroundOutput::new(store.clone(), identity());
        let mut seen = 0usize;
        let tail_chars = 10;

        assert_eq!(
            output.progress_if_new(&mut seen, tail_chars),
            None,
            "还没有输出就不报"
        );
        // 前台等待期内的字节只在内存里：没落盘就不该报进度
        output
            .push(OutputStream::Stdout, b"step 1 ok\n", false)
            .await;
        assert_eq!(
            output.progress_if_new(&mut seen, tail_chars),
            None,
            "还在内存里、没落盘的不报"
        );
        output
            .push(OutputStream::Stdout, b"step 2 ok\n", true)
            .await;
        // 尾部按 tail_chars 截：报的是最后 10 个字符，正好是刚落盘的这一行
        assert_eq!(
            output.progress_if_new(&mut seen, tail_chars).as_deref(),
            Some("step 2 ok\n")
        );
        assert_eq!(
            output.progress_if_new(&mut seen, tail_chars),
            None,
            "同一份输出不重复报"
        );

        let long = "x".repeat(tail_chars + 50);
        output
            .push(OutputStream::Stdout, long.as_bytes(), true)
            .await;
        let tail = output
            .progress_if_new(&mut seen, tail_chars)
            .expect("有新输出就该报");
        assert_eq!(tail.chars().count(), tail_chars);
        assert!(tail.chars().all(|ch| ch == 'x'), "{tail}");
        assert_eq!(
            store.text(),
            format!("step 1 ok\nstep 2 ok\n{long}"),
            "首块落盘时整份历史一并交给出口，其后逐块追加"
        );
    }

    /// 通知与落盘的先后：报了进度时字节已经交给出口（出口的契约是「返回即落盘」，
    /// 那一半由实现的用例守）
    #[tokio::test]
    async fn progress_is_reported_only_after_the_bytes_reach_the_store() {
        let store = Arc::new(RecordingStore::default());
        let mut output = BackgroundOutput::new(store.clone(), identity());
        let mut seen = 0usize;

        output.push(OutputStream::Stdout, b"first\n", true).await;
        assert_eq!(
            output.progress_if_new(&mut seen, 100).as_deref(),
            Some("first\n")
        );
        assert_eq!(store.text(), "first\n", "报了进度，字节就必须已经交给出口");

        output.push(OutputStream::Stdout, b"second\n", true).await;
        assert_eq!(
            output.progress_if_new(&mut seen, 100).as_deref(),
            Some("first\nsecond\n")
        );
        assert_eq!(store.text(), "first\nsecond\n");
    }

    /// 写盘失败不报进度：留痕在 write_error（终态通知会说），进度不假装有
    #[tokio::test]
    async fn write_failure_reports_no_progress() {
        let mut output = BackgroundOutput::new(Arc::new(FailingStore), identity());
        let mut seen = 0usize;

        output.push(OutputStream::Stdout, b"lost\n", true).await;
        assert_eq!(
            output.write_error.as_deref(),
            Some("打开输出文件失败: test"),
            "出口给的失败原因原样留痕"
        );
        assert_eq!(
            output.progress_if_new(&mut seen, 100),
            None,
            "没落盘就不报进度"
        );
        // 内存里的文本视图照常可读（前台回传不依赖文件）
        assert_eq!(output.stdout_text(), "lost\n");
    }

    /// 账目：时间序与分流各自记账、终态说明不进分流、
    /// ensure 幂等（重复调用不重复写）
    #[tokio::test]
    async fn output_sink_keeps_streams_and_notice_separate() {
        let store = Arc::new(RecordingStore::default());
        let mut output = BackgroundOutput::new(store.clone(), identity());

        // 未落盘阶段也能先聚合（前台等待期）
        output.push(OutputStream::Stdout, b"out-1 ", false).await;
        output.push(OutputStream::Stderr, b"err-1 ", false).await;
        output.ensure_streaming().await; // 补写历史字节
        output.push(OutputStream::Stdout, b"out-2", true).await;
        output.push_notice("terminated by user").await;

        let file = store.text();
        assert_eq!(file, "out-1 err-1 out-2\nterminated by user\n");
        assert_eq!(output.sink.stdout.to_vec(), b"out-1 out-2");
        assert_eq!(output.sink.stderr.to_vec(), b"err-1 ");

        // 幂等：重复 ensure 不产生重复内容
        output.ensure_streaming().await;
        assert_eq!(store.text(), file);
    }

    /// 通道的前台语义：等待期内的字节只在内存；转后台后第一块到达即补开落盘，
    /// 之前的历史字节一并写进文件
    #[tokio::test]
    async fn channel_starts_streaming_once_the_waiter_gives_up() {
        let store = Arc::new(RecordingStore::default());
        let (tx, _rx) = tokio::sync::oneshot::channel();
        let handoff = Arc::new(BackgroundHandoff::new(tx));
        let channel = OutputChannel::new(store.clone(), identity(), Some(handoff.clone()));

        channel.push(OutputStream::Stdout, b"waiting\n").await;
        assert_eq!(store.text(), "", "前台等待期内不落盘");
        assert!(
            !handoff.promote(),
            "等待者放弃：返回 false 表示作业转为后台继续"
        );
        channel.push(OutputStream::Stdout, b"background\n").await;
        assert_eq!(
            store.text(),
            "waiting\nbackground\n",
            "转后台后第一块到达时补写历史字节"
        );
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
