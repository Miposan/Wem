//! 指纹的持久化 — 数据根下的 file_tracker.json
//!
//! 内核的 FileReadTracker 只产出整份指纹（FingerprintStore）；存哪、什么格式
//! 在这里。文件名与形状是既有布局：重启后的 daemon 读回同一份，
//! 「自己编辑过的文件自己应该知道」跨重启成立

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use wem_agent_core::agent::tools::file_tracker::{FingerprintStore, TrackedFile};

/// file_tracker.json 的文件名（数据根下）
const FILE_NAME: &str = "file_tracker.json";

pub struct FileFingerprintStore {
    path: PathBuf,
}

impl FileFingerprintStore {
    /// 数据根下的默认位置（daemon 启动时装一次）
    pub fn at_data_root() -> Self {
        Self {
            path: wem_layout::data_root().join(FILE_NAME),
        }
    }

    /// 指定位置（测试用）
    pub fn at(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl FingerprintStore for FileFingerprintStore {
    /// 读回上次留下的指纹；文件不存在或坏了都按「没有存过」处理——
    /// 指纹只是省一次重读，读不回来最多让模型多读一次文件，不该挡住启动
    fn load(&self) -> Vec<TrackedFile> {
        std::fs::read(&self.path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<Entry>>(&bytes).ok())
            .map(|entries| entries.into_iter().map(Entry::into_tracked).collect())
            .unwrap_or_default()
    }

    /// 整份替换写穿。失败只留痕：持久化失败不能反过来挡编辑
    fn save(&self, files: &[TrackedFile]) {
        let entries: Vec<Entry> = files.iter().map(Entry::from_tracked).collect();
        match serde_json::to_vec(&entries) {
            Ok(bytes) => {
                if let Err(e) = std::fs::write(&self.path, bytes) {
                    tracing::debug!("file_tracker 持久化失败: {e}");
                }
            }
            Err(e) => tracing::debug!("file_tracker 序列化失败: {e}"),
        }
    }
}

/// 文件里的条目形状（字段名是对旧数据的承诺，不改）
#[derive(Serialize, Deserialize)]
struct Entry {
    agent: String,
    path: PathBuf,
    hash: u64,
    size: u64,
}

impl Entry {
    fn from_tracked(file: &TrackedFile) -> Self {
        Self {
            agent: file.agent.clone(),
            path: file.path.clone(),
            hash: file.hash,
            size: file.size,
        }
    }

    fn into_tracked(self) -> TrackedFile {
        TrackedFile {
            agent: self.agent,
            path: self.path,
            hash: self.hash,
            size: self.size,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use wem_agent_core::agent::tools::file_tracker::FileReadTracker;

    /// 文件形状不变：写出的 json 与旧格式逐字节相同（daemon 重启读回同一份）
    #[test]
    fn writes_the_legacy_json_shape() {
        let dir = tempfile::tempdir().expect("系统临时目录不可用");
        let store = FileFingerprintStore::at(dir.path().join("file_tracker.json"));
        store.save(&[TrackedFile {
            agent: "main".into(),
            path: PathBuf::from("l:/work/a.rs"),
            hash: 7,
            size: 42,
        }]);
        assert_eq!(
            std::fs::read_to_string(store.path()).unwrap(),
            r#"[{"agent":"main","path":"l:/work/a.rs","hash":7,"size":42}]"#
        );
        assert_eq!(store.load().len(), 1);
    }

    /// 读不回来按「没有存过」：文件不存在、内容坏了都不报错
    #[test]
    fn missing_or_broken_file_loads_nothing() {
        let dir = tempfile::tempdir().expect("系统临时目录不可用");
        let store = FileFingerprintStore::at(dir.path().join("file_tracker.json"));
        assert!(store.load().is_empty());
        std::fs::write(store.path(), "not json").unwrap();
        assert!(store.load().is_empty());
    }

    /// 跨重启往返：第一个实例的指纹经文件交给第二个实例，verify 仍放行
    #[test]
    fn fingerprints_survive_a_restart_through_the_file() {
        let dir = tempfile::tempdir().expect("系统临时目录不可用");
        let store = Arc::new(FileFingerprintStore::at(
            dir.path().join("file_tracker.json"),
        ));
        let cwd = Path::new("/work");
        let path = PathBuf::from("a.rs");

        let first = FileReadTracker::persistent(store.clone());
        first.touch("main", &path, cwd, 10, 100);
        drop(first);

        let second = FileReadTracker::persistent(store);
        assert!(second.verify("main", &path, cwd, 10, 100).is_ok());
        assert!(second.verify("main", &path, cwd, 12, 200).is_err());
    }
}
