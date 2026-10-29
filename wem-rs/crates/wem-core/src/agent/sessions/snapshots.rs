//! Snapshots — 编辑快照（撤销的数据层）
//!
//! 快照点 = 一轮（一次 run / 一个 AgentLoop 实例）编辑前的原文集合。
//! 存储：<data_root>/sessions/<session_id>/snapshots/<point>/
//!   manifest.json   { created_at, files: [{ path(绝对), stored, size }] }
//!   f0 / f1 / ...   原文按序号存（原文件名可能含非法字符或重名，序号最稳）
//!
//! 与事件日志的关系：快照是附属数据（与 tools/ 落盘同一生命周期），不写
//! 事件日志——恢复动作经 SystemNotice 写日志告知模型；会话销毁随数据目录清理。
//! 全部保留到会话销毁，不做中途淘汰（简单可预期；有真实磁盘压力再加）。

use std::path::{Path, PathBuf};

/// 会话快照存储（按 session_id 派生根目录；无状态，随用随建）
pub struct SnapshotStore {
    root: PathBuf,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct SnapshotManifest {
    pub created_at: String,
    pub files: Vec<SnapshotEntry>,
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub struct SnapshotEntry {
    /// 原文件绝对路径（恢复写回的目标）
    pub path: String,
    /// 存储文件名（f0/f1/…；序号规避非法字符与重名）
    pub stored: String,
    pub size: u64,
}

impl SnapshotStore {
    pub fn new(session_id: &str) -> Self {
        Self {
            root: wem_protocol::paths::data_root()
                .join("sessions")
                .join(session_id)
                .join("snapshots"),
        }
    }

    /// 开启新快照点（目录 + 初始 manifest），返回点 id。
    /// id = 毫秒时间戳 + 4 位短随机（可按时间排序、防同毫秒碰撞）
    pub fn open_point(&self) -> Option<String> {
        let millis = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_millis();
        let id = format!(
            "{millis}-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..4]
        );
        std::fs::create_dir_all(self.root.join(&id)).ok()?;
        self.write_manifest(
            &id,
            &SnapshotManifest {
                created_at: crate::util::now_iso(),
                files: Vec::new(),
            },
        );
        Some(id)
    }

    /// 保存一个文件的当前原文到点（返回是否成功；失败不阻塞编辑）
    pub fn save_file(&self, point: &str, path: &Path) -> bool {
        let Ok(content) = std::fs::read(path) else {
            return false;
        };
        let mut manifest = self.read_manifest(point).unwrap_or(SnapshotManifest {
            created_at: crate::util::now_iso(),
            files: Vec::new(),
        });
        let stored = format!("f{}", manifest.files.len());
        if std::fs::write(self.root.join(point).join(&stored), &content).is_err() {
            return false;
        }
        manifest.files.push(SnapshotEntry {
            path: path.to_string_lossy().into_owned(),
            stored,
            size: content.len() as u64,
        });
        self.write_manifest(point, &manifest);
        true
    }

    /// 点列表（按 id 倒序 = 时间倒序）；同时返回 manifest 供 UI 展示文件数
    pub fn list_points(&self) -> Vec<(String, SnapshotManifest)> {
        let Ok(entries) = std::fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut out: Vec<(String, SnapshotManifest)> = entries
            .flatten()
            .filter(|e| e.path().is_dir())
            .filter_map(|e| {
                let id = e.file_name().to_string_lossy().into_owned();
                let m = self.read_manifest(&id)?;
                Some((id, m))
            })
            .collect();
        out.sort_by(|a, b| b.0.cmp(&a.0));
        out
    }

    /// 读某点保存的原文（审查/恢复用）
    pub fn read_stored(&self, point: &str, entry: &SnapshotEntry) -> Option<Vec<u8>> {
        std::fs::read(self.root.join(point).join(&entry.stored)).ok()
    }

    /// 把点内文件写回原路径（覆盖写回）。返回恢复的文件数
    pub fn restore(&self, point: &str) -> Result<usize, String> {
        let manifest = self
            .read_manifest(point)
            .ok_or_else(|| format!("快照点不存在：{point}"))?;
        let mut restored = 0usize;
        for entry in &manifest.files {
            let Some(content) = self.read_stored(point, entry) else {
                continue;
            };
            // 目标目录可能已不在：重建
            if let Some(parent) = Path::new(&entry.path).parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            if std::fs::write(&entry.path, content).is_ok() {
                restored += 1;
            }
        }
        Ok(restored)
    }

    fn manifest_path(&self, point: &str) -> PathBuf {
        self.root.join(point).join("manifest.json")
    }

    fn read_manifest(&self, point: &str) -> Option<SnapshotManifest> {
        let text = std::fs::read_to_string(self.manifest_path(point)).ok()?;
        serde_json::from_str(&text).ok()
    }

    fn write_manifest(&self, point: &str, m: &SnapshotManifest) {
        if let Ok(text) = serde_json::to_string_pretty(m) {
            let _ = std::fs::write(self.manifest_path(point), text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 开点 → 存两文件 → 列表 → 恢复：内容逐字节还原；
    /// 恢复前状态另存（撤销自身可撤销）由调用方（Session::rewind）编排
    #[test]
    fn snapshot_roundtrip() {
        // 独立会话 id 隔开测试与真实数据
        let sid = format!("test-snap-{}", std::process::id());
        let store = SnapshotStore::new(&sid);
        let dir = std::env::temp_dir().join(format!("wem_snap_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        std::fs::write(&a, "original-a").unwrap();
        std::fs::write(&b, "original-b").unwrap();

        let point = store.open_point().expect("开点");
        assert!(store.save_file(&point, &a));
        assert!(store.save_file(&point, &b));
        assert!(
            !store.save_file(&point, &dir.join("missing.txt")),
            "缺文件不落点"
        );

        let list = store.list_points();
        assert!(list.iter().any(|(id, _)| id == &point));
        let manifest = &list.iter().find(|(id, _)| id == &point).unwrap().1;
        assert_eq!(manifest.files.len(), 2, "缺文件未进 manifest");

        // 改动后恢复 → 原文回来
        std::fs::write(&a, "changed-a").unwrap();
        std::fs::write(&b, "changed-b").unwrap();
        let n = store.restore(&point).expect("恢复");
        assert_eq!(n, 2);
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "original-a");
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "original-b");

        // 清理
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(wem_protocol::paths::data_root().join("sessions").join(&sid)).ok();
    }
}
