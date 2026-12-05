//! 后台命令的输出落盘 — 会话数据目录里的 bg-<id>.txt
//!
//! 框架（core 的 background）只交出「这份作业的输出字节」；写到哪、怎么偏移、
//! 何时刷新在这里。布局是业务的：会话数据目录 agents/<agent_id>/tools/bg-<id>.txt
//!（与工具超大输出落盘同一处，重启后路径仍有效，task_output 按它续读）。
//!
//! 「返回即落盘」是不变量：进度与完成通知里的尾部只在字节落盘之后才发出，
//! 读侧拿到通知再去读文件不会读到通知之前的状态。write_all 返回不等于落盘
//!（tokio 的写缓冲），必须 flush 后才算

use std::path::PathBuf;

use tokio::io::AsyncWriteExt as _;
use tokio::sync::Mutex;

use wem_agent_core::agent::background::OutputStore;

pub struct FileOutputStore {
    path: PathBuf,
    /// 运行期的追加句柄（open 建、close 释放）；错误后置空，避免反复重试同一故障
    file: Mutex<Option<tokio::fs::File>>,
}

impl FileOutputStore {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            file: Mutex::new(None),
        }
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }
}

/// 写一块并等它落到磁盘。tokio::fs::File 的 write_all 只把字节交给写缓冲，
/// 真正的写在阻塞池上异步进行；flush 才等它完成
async fn write_to_disk(file: &mut tokio::fs::File, bytes: &[u8]) -> std::io::Result<()> {
    file.write_all(bytes).await?;
    file.flush().await
}

#[async_trait::async_trait]
impl OutputStore for FileOutputStore {
    /// 建目录、开追加句柄、补写历史字节。失败原因原样交给框架，
    /// 它会进终态通知的「输出持久化失败」说明
    async fn open(&self, initial: &[u8]) -> Result<(), String> {
        let mut guard = self.file.lock().await;
        if guard.is_some() {
            return Ok(());
        }
        if let Some(parent) = self.path.parent()
            && let Err(e) = tokio::fs::create_dir_all(parent).await
        {
            tracing::warn!("后台任务输出目录创建失败: {e}");
            return Err(format!("创建输出目录失败: {e}"));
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
                return Err(format!("打开输出文件失败: {e}"));
            }
        };
        if let Err(e) = write_to_disk(&mut file, initial).await {
            tracing::warn!("后台任务输出落盘失败: {e}");
            return Err(format!("写入输出文件失败: {e}"));
        }
        *guard = Some(file);
        Ok(())
    }

    async fn append(&self, bytes: &[u8]) -> Result<(), String> {
        let mut guard = self.file.lock().await;
        let Some(file) = guard.as_mut() else {
            return Ok(());
        };
        match write_to_disk(file, bytes).await {
            Ok(()) => Ok(()),
            Err(e) => {
                tracing::warn!("后台任务输出落盘失败: {e}");
                // 句柄丢掉：后续块不再往一个坏掉的写端里塞
                *guard = None;
                Err(format!("写入输出文件失败: {e}"))
            }
        }
    }

    async fn close(&self) -> Result<(), String> {
        let mut guard = self.file.lock().await;
        let Some(mut file) = guard.take() else {
            return Ok(());
        };
        if let Err(e) = file.flush().await {
            tracing::warn!("后台任务输出刷新失败: {e}");
            return Err(format!("刷新输出文件失败: {e}"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use wem_agent_core::agent::background::{OutputChannel, OutputCleaner, OutputStream};

    fn identity() -> OutputCleaner {
        Arc::new(|text: &str| text.to_string())
    }

    /// 「返回即落盘」：append 返回后立刻读文件，字节必须在里面
    #[tokio::test]
    async fn bytes_are_on_disk_when_append_returns() {
        let dir = tempfile::tempdir().expect("系统临时目录不可用");
        let path = dir.path().join("nested").join("out.txt");
        let store = FileOutputStore::new(path.clone());
        store.open(b"first\n").await.expect("open");
        store.append(b"second\n").await.expect("append");
        assert_eq!(
            tokio::fs::read_to_string(&path).await.unwrap(),
            "first\nsecond\n",
            "报了进度时文件里就必须有（open 建目录、补写历史，append 逐块追加）"
        );
        store.close().await.expect("close");
    }

    /// 打开失败把原因交给框架（进终态通知）；同一实现不再重试
    #[tokio::test]
    async fn open_failure_reports_a_reason() {
        let dir = tempfile::tempdir().expect("系统临时目录不可用");
        // 输出路径是个目录：打开必然失败
        let store = FileOutputStore::new(dir.path().to_path_buf());
        let error = store.open(b"x").await.expect_err("目录当文件打不开");
        assert!(error.starts_with("打开输出文件失败: "), "{error}");
    }

    /// 封闭之后再追加是空操作（迟到的管道块不重建文件）
    #[tokio::test]
    async fn append_after_close_is_a_noop() {
        let dir = tempfile::tempdir().expect("系统临时目录不可用");
        let path = dir.path().join("out.txt");
        let store = FileOutputStore::new(path.clone());
        store.open(b"kept\n").await.expect("open");
        store.close().await.expect("close");
        store.append(b"late\n").await.expect("append 不报错");
        assert_eq!(tokio::fs::read_to_string(&path).await.unwrap(), "kept\n");
    }

    /// 与聚合态合起来看：转后台后的输出经通道进本实现，文件里是原始字节
    #[tokio::test]
    async fn channel_writes_raw_bytes_through_the_file_store() {
        let dir = tempfile::tempdir().expect("系统临时目录不可用");
        let path = dir.path().join("out.txt");
        let channel = OutputChannel::new(
            Arc::new(FileOutputStore::new(path.clone())),
            identity(),
            None,
        );
        let raw = b"\x1b[31mred\x1b[0m\n";
        channel.push(OutputStream::Stdout, raw).await;
        assert_eq!(
            tokio::fs::read(&path).await.unwrap(),
            raw.as_slice(),
            "落盘是原始字节（清洗只进模型视图）"
        );
        channel.close().await;
    }
}
