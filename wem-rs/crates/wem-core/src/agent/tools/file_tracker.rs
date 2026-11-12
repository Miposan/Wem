//! 文件修改追踪——Session 内按 agent 隔离，记录最后操作文件时的 mtime。
//!
//! file_read/file_write 执行后调用 touch 记录 mtime；
//! apply_patch 执行前调用 verify 检查文件是否被外部改过。
//! 不一致 = 文件被外部修改 → 拒绝编辑，要求重新读取。
//!
//! 按 (agent_id, path) 做 key——Session 由所属实例隔离。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

/// 单个 Session 内的文件 mtime 追踪器（按 agent 隔离）。
/// 由 ExecutionResources 持有，通过 ToolContext 注入每次工具调用。
pub struct FileReadTracker {
    /// (agent_id, file_path) → mtime
    files: Mutex<HashMap<(String, PathBuf), SystemTime>>,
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

    /// 记录文件最后一次被 agent 操作时的 mtime。
    pub fn touch(&self, agent_id: &str, path: PathBuf, mtime: SystemTime) {
        self.files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert((agent_id.to_string(), path), mtime);
    }

    /// 验证文件自上次这个 agent 操作后是否未被外部修改。
    ///
    /// 返回 Ok(()) = 安全，可以编辑。
    /// 返回 Err(message) = 文件被外部改过或从未被读取，应拒绝编辑。
    pub fn verify(
        &self,
        agent_id: &str,
        path: &Path,
        current_mtime: SystemTime,
    ) -> Result<(), String> {
        let files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        match files.get(&(agent_id.to_string(), path.to_path_buf())) {
            None => Err(
                "File has not been read by this agent. Use file_read first to see current content."
                    .to_string(),
            ),
            Some(recorded) if *recorded != current_mtime => {
                Err("File has been modified since last read. \
                 Re-read the file with file_read before editing."
                    .to_string())
            }
            Some(_) => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_are_isolated() {
        let tracker = FileReadTracker::new();
        let path = PathBuf::from("tracked.txt");
        let mtime = SystemTime::now();
        tracker.touch("main", path.clone(), mtime);
        tracker.touch("sub", path.clone(), mtime);

        assert!(tracker.verify("main", &path, mtime).is_ok());
        assert!(tracker.verify("sub", &path, mtime).is_ok());
        assert!(tracker.verify("other", &path, mtime).is_err());
    }
}
