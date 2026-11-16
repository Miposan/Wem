//! 文件修改追踪——Session 内按 agent 隔离，记录最后操作文件时的 mtime 与大小。
//!
//! file_read/file_write 执行后调用 touch 记录 mtime；
//! apply_patch 执行前调用 verify 检查文件是否被外部改过。
//! 不一致 = 文件被外部修改 → 拒绝编辑，要求重新读取。
//!
//! 按 (agent_id, 归一化路径) 做 key——Session 由所属实例隔离。
//! 归一化是必须的：同一个文件会被写成 `L:/a/b.rs`、`L:\a\b.rs`、相对路径
//! 等多种形态，裸 PathBuf 比较会把它们当成三个文件，导致「明明读过却报
//! has not been read」（历史数据分析里 65 次这类失败中有 16 次可证明是
//! 路径写法差异）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

/// 单个 Session 内的文件 mtime 追踪器（按 agent 隔离）。
/// 由 ExecutionResources 持有，通过 ToolContext 注入每次工具调用。
pub struct FileReadTracker {
    /// (agent_id, 归一化路径) → (mtime, size)
    files: Mutex<HashMap<(String, PathBuf), (SystemTime, u64)>>,
}

impl Default for FileReadTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl FileReadTracker {
    pub fn new() -> Self {
        Self {
            files: Mutex::new(HashMap::new()),
        }
    }

    /// 记录文件最后一次被 agent 操作时的 mtime 与大小。
    pub fn touch(
        &self,
        agent_id: &str,
        path: &Path,
        working_dir: &Path,
        mtime: SystemTime,
        size: u64,
    ) {
        self.files.lock().unwrap_or_else(|e| e.into_inner()).insert(
            (agent_id.to_string(), path_key(path, working_dir)),
            (mtime, size),
        );
    }

    /// 验证文件自上次这个 agent 操作后是否未被外部修改。
    ///
    /// 返回 Ok(()) = 安全，可以编辑。
    /// 返回 Err(message) = 文件被外部改过或从未被读取，应拒绝编辑。
    pub fn verify(
        &self,
        agent_id: &str,
        path: &Path,
        working_dir: &Path,
        current_mtime: SystemTime,
        current_size: u64,
    ) -> Result<(), String> {
        let files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        match files.get(&(agent_id.to_string(), path_key(path, working_dir))) {
            None => Err(
                "File has not been read by this agent. Use file_read first to see current content."
                    .to_string(),
            ),
            Some((recorded, size)) if *recorded != current_mtime || *size != current_size => {
                Err("File has been modified since last read. \
                 Re-read the file with file_read before editing."
                    .to_string())
            }
            Some(_) => Ok(()),
        }
    }
}

/// 归一化路径 key：同一文件的不同写法必须落成同一个 key。
///
/// - 相对路径按会话工作目录补全（模型两种写法都可能给出）
/// - 分隔符统一为 '/'，折叠重复分隔符，去掉末尾分隔符
/// - Windows 大小写不敏感：整体小写化（盘符与目录都按小写比）
pub fn path_key(path: &Path, working_dir: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        working_dir.join(path)
    };
    let mut text = absolute.to_string_lossy().replace('\\', "/");
    while text.contains("//") {
        text = text.replace("//", "/");
    }
    let text = text.trim_end_matches('/');
    if cfg!(windows) {
        PathBuf::from(text.to_lowercase())
    } else {
        PathBuf::from(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_are_isolated() {
        let tracker = FileReadTracker::new();
        let cwd = Path::new("/work");
        let path = PathBuf::from("tracked.txt");
        let mtime = SystemTime::now();
        tracker.touch("main", &path, cwd, mtime, 7);
        tracker.touch("sub", &path, cwd, mtime, 7);

        assert!(tracker.verify("main", &path, cwd, mtime, 7).is_ok());
        assert!(tracker.verify("sub", &path, cwd, mtime, 7).is_ok());
        assert!(tracker.verify("other", &path, cwd, mtime, 7).is_err());
    }

    /// 同一文件的不同写法必须落成同一个 key：分隔符、大小写、相对/绝对
    ///（历史数据里 16 次「读过却报未读」正是这些差异造成的）
    #[test]
    fn path_key_normalizes_spelling() {
        let cwd = Path::new("L:\\CCSpace\\Wem");
        let a = path_key(Path::new("L:\\CCSpace\\Wem\\src\\main.rs"), cwd);
        let b = path_key(Path::new("L:/CCSpace/Wem/src/main.rs"), cwd);
        let c = path_key(Path::new("src/main.rs"), cwd);
        assert_eq!(a, b, "分隔符方向不应影响 key");
        assert_eq!(a, c, "相对与绝对路径应归一");
        if cfg!(windows) {
            let upper = path_key(Path::new("L:\\CCSPACE\\Wem\\SRC\\MAIN.RS"), cwd);
            assert_eq!(a, upper, "Windows 大小写不敏感");
        }
    }

    /// 记录了 size：mtime 相同但大小变了（粗粒度 mtime 的文件系统）也算被改过
    #[test]
    fn size_change_marks_modified() {
        let tracker = FileReadTracker::new();
        let cwd = Path::new("/work");
        let path = PathBuf::from("a.rs");
        let mtime = SystemTime::now();
        tracker.touch("main", &path, cwd, mtime, 10);
        assert!(tracker.verify("main", &path, cwd, mtime, 10).is_ok());
        assert!(tracker.verify("main", &path, cwd, mtime, 11).is_err());
    }
}
