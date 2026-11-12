//! OutputLog — 进程输出累积日志（带容量上限 + 读偏移）

/// 进程输出累积日志。增量读取：每次 drain_increment() 返回自上次以来的新输出。
/// 超容量时丢弃最旧字节并打省略标记。
#[derive(Default)]
pub(crate) struct OutputLog {
    data: Vec<u8>,
    cap: usize,
    read_at: usize,
    dropped_head: usize,
}

impl OutputLog {
    pub(crate) fn new(cap: usize) -> Self {
        Self {
            data: Vec::new(),
            cap,
            read_at: 0,
            dropped_head: 0,
        }
    }

    pub(crate) fn push(&mut self, bytes: &[u8]) {
        self.data.extend_from_slice(bytes);
        if self.data.len() > self.cap {
            let drop = self.data.len() - self.cap;
            self.dropped_head += drop;
            self.data.drain(..drop);
            self.read_at = self.read_at.saturating_sub(drop);
        }
    }

    pub(crate) fn has_unread(&self) -> bool {
        self.read_at < self.data.len() || self.dropped_head > 0
    }

    /// 自上次调用以来的新输出（若发生过丢弃，前面补省略标记）
    pub(crate) fn drain_increment(&mut self) -> String {
        let start = self.read_at;
        self.read_at = self.data.len();
        let dropped = std::mem::take(&mut self.dropped_head);
        let mut out = String::new();
        if dropped > 0 {
            out.push_str(&format!("\n[... {} bytes earlier omitted ...]\n", dropped));
        }
        out.push_str(&String::from_utf8_lossy(&self.data[start..]));
        out
    }
}
