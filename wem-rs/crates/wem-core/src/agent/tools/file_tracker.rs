//! 文件修改追踪——按 session + agent 隔离，记录 agent 最后操作文件时的 mtime。
//!
//! file_read/file_write 执行后调用 touch 记录 mtime；
//! apply_patch 执行前调用 verify 检查文件是否被外部改过。
//! 不一致 = 文件被外部修改 → 拒绝编辑，要求重新读取。
//!
//! 按 (session_id, agent_id, path) 做 key——不同 agent 的读取记录互不影响。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

/// 跨工具调用共享的文件 mtime 追踪器（按 session + agent 隔离）。
/// 存储在 ToolRegistry 中，通过 ToolContext 注入每次工具调用。
pub struct FileReadTracker {
    /// (session_id, agent_id, file_path) → mtime
    files: Mutex<HashMap<(String, String, PathBuf), SystemTime>>,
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

    /// 记录文件在指定 session 中最后一次被 agent 操作时的 mtime。
    pub fn touch(&self, session_id: &str, agent_id: &str, path: PathBuf, mtime: SystemTime) {
        self.files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert((session_id.to_string(), agent_id.to_string(), path), mtime);
    }

    /// 验证文件自上次这个 agent 操作后是否未被外部修改。
    ///
    /// 返回 Ok(()) = 安全，可以编辑。
    /// 返回 Err(message) = 文件被外部改过或从未被读取，应拒绝编辑。
    pub fn verify(
        &self,
        session_id: &str,
        agent_id: &str,
        path: &Path,
        current_mtime: SystemTime,
    ) -> Result<(), String> {
        let files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        match files.get(&(
            session_id.to_string(),
            agent_id.to_string(),
            path.to_path_buf(),
        )) {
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

    /// 清除指定 session 的所有追踪记录（session 结束时调用，防内存泄漏）。
    pub fn clear_session(&self, session_id: &str) {
        let mut files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        files.retain(|(sid, _, _), _| sid != session_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_session_only_removes_that_session() {
        let tracker = FileReadTracker::new();
        let path = PathBuf::from("tracked.txt");
        let mtime = SystemTime::now();
        tracker.touch("s1", "main", path.clone(), mtime);
        tracker.touch("s1", "sub", path.clone(), mtime);
        tracker.touch("s2", "main", path.clone(), mtime);

        assert!(tracker.verify("s1", "main", &path, mtime).is_ok());
        assert!(tracker.verify("s1", "sub", &path, mtime).is_ok());

        tracker.clear_session("s1");

        assert!(tracker.verify("s1", "main", &path, mtime).is_err());
        assert!(tracker.verify("s1", "sub", &path, mtime).is_err());
        assert!(tracker.verify("s2", "main", &path, mtime).is_ok());
    }
}
