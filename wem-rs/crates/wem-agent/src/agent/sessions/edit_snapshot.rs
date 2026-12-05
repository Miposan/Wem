//! EditSnapshot — 编辑快照（撤销的数据层）：内核 EditSnapshotStore 的实现
//!
//! 快照点 = 一轮（一次 run / 一个 AgentLoop 实例）编辑前的原文集合。
//! 存储：<data_root>/sessions/<session_id>/snapshots/<point>/
//!   manifest.json   { created_at, files: [{ path(绝对), stored, size }] }
//!   f0 / f1 / ...   原文按序号存（原文件名可能含非法字符或重名，序号最稳）
//!
//! 与消息历史的关系：快照是附属数据（与 tools/ 落盘同一生命周期），不写
//! 消息历史——恢复动作经 SystemNotice 写日志告知模型；会话销毁随数据目录清理。
//! 全部保留到会话销毁，不做中途淘汰（简单可预期；有真实磁盘压力再加）。

use std::path::{Path, PathBuf};

use wem_agent_core::agent::tools::EditSnapshotStore;

/// 会话快照存储（按 session_id 派生根目录；无状态，随用随建）
pub struct SnapshotStore {
    root: PathBuf,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct SnapshotManifest {
    /// 快照点创建时刻（RPC 回给客户端排序用）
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
    #[serde(default = "default_existed")]
    pub existed: bool,
}

fn default_existed() -> bool {
    true
}

#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub struct RestoreIntent {
    pub target_point: String,
    pub undo_point: String,
    pub target_seq: i64,
    pub before_seq: i64,
}

impl SnapshotStore {
    pub fn new(session_id: &str) -> Self {
        Self {
            root: wem_layout::session_dir(session_id).join("snapshots"),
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
        match self.write_manifest(
            &id,
            &SnapshotManifest {
                created_at: crate::time::now_iso(),
                files: Vec::new(),
            },
        ) {
            Ok(()) => Some(id),
            Err(error) => {
                tracing::warn!(point = %id, %error, "快照 manifest 初始化失败");
                let _ = std::fs::remove_dir_all(self.root.join(&id));
                None
            }
        }
    }

    /// 保存一个文件的当前原文到点（返回是否成功；失败不阻塞编辑）
    pub fn save_file(&self, point: &str, path: &Path) -> bool {
        self.save_file_state(point, path).is_some()
    }

    /// 保存文件当前状态；缺失也是一种状态，恢复中断时要删掉新创建的文件。
    fn save_file_state(&self, point: &str, path: &Path) -> Option<bool> {
        let (content, existed) = match std::fs::read(path) {
            Ok(content) => (content, true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (Vec::new(), false),
            Err(_) => return None,
        };
        let mut manifest = self.read_manifest(point).unwrap_or(SnapshotManifest {
            created_at: crate::time::now_iso(),
            files: Vec::new(),
        });
        let stored = format!("f{}", manifest.files.len());
        if std::fs::write(self.root.join(point).join(&stored), &content).is_err() {
            return None;
        }
        manifest.files.push(SnapshotEntry {
            path: path.to_string_lossy().into_owned(),
            stored: stored.clone(),
            size: content.len() as u64,
            existed,
        });
        match self.write_manifest(point, &manifest) {
            Ok(()) => Some(existed),
            Err(error) => {
                tracing::warn!(%point, %error, "快照 manifest 写入失败");
                let _ = std::fs::remove_file(self.root.join(point).join(&stored));
                None
            }
        }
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

    /// 读某点保存的原文（恢复用）
    fn read_stored(&self, point: &str, entry: &SnapshotEntry) -> Option<Vec<u8>> {
        std::fs::read(self.root.join(point).join(&entry.stored)).ok()
    }

    /// 把点内文件写回原路径（覆盖写回）。返回恢复的文件数
    pub fn restore(&self, point: &str) -> Result<usize, String> {
        let manifest = self
            .read_manifest(point)
            .ok_or_else(|| format!("快照点不存在：{point}"))?;
        let mut restored = 0usize;
        for entry in &manifest.files {
            if !entry.existed {
                match std::fs::remove_file(&entry.path) {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(format!("删除 {} 失败: {error}", entry.path)),
                }
                restored += 1;
                continue;
            }
            let Some(content) = self.read_stored(point, entry) else {
                return Err(format!("快照 {point} 缺少文件 {}", entry.stored));
            };
            // 目标目录可能已不在：重建
            if let Some(parent) = Path::new(&entry.path).parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|error| format!("创建 {} 失败: {error}", parent.display()))?;
            }
            std::fs::write(&entry.path, content)
                .map_err(|error| format!("恢复 {} 失败: {error}", entry.path))?;
            restored += 1;
        }
        Ok(restored)
    }

    pub fn begin_restore(
        &self,
        target_point: &str,
        target_seq: i64,
        before_seq: i64,
    ) -> Result<(RestoreIntent, usize), String> {
        let target = self
            .read_manifest(target_point)
            .ok_or_else(|| format!("快照点不存在：{target_point}"))?;
        let Some(undo_point) = self.open_point() else {
            return Err("无法创建回退撤销点".to_string());
        };
        for entry in &target.files {
            self.save_file_state(&undo_point, Path::new(&entry.path));
        }
        let intent = RestoreIntent {
            target_point: target_point.to_string(),
            undo_point,
            target_seq,
            before_seq,
        };
        self.write_restore_intent(&intent)?;
        match self.restore(target_point) {
            Ok(count) => Ok((intent, count)),
            Err(error) => match self.rollback_restore_intent(&intent) {
                Ok(_) => {
                    self.finish_restore(&intent);
                    Err(error)
                }
                Err(rollback_error) => Err(format!("{error}; 回滚撤销点失败: {rollback_error}")),
            },
        }
    }

    pub fn pending_restore(&self) -> Result<Option<RestoreIntent>, String> {
        let text = match std::fs::read_to_string(self.restore_intent_path()) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("读取恢复意向失败: {error}")),
        };
        serde_json::from_str(&text)
            .map(Some)
            .map_err(|error| format!("解析恢复意向失败: {error}"))
    }

    pub fn finish_restore(&self, _intent: &RestoreIntent) {
        if let Err(error) = std::fs::remove_file(self.restore_intent_path())
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "删除恢复意向失败；下次装载会按已提交事件重放");
        }
    }

    pub fn rollback_restore_intent(&self, intent: &RestoreIntent) -> Result<usize, String> {
        self.restore(&intent.undo_point)
    }

    pub fn recover_restore(&self, committed: bool) -> Result<usize, String> {
        let intent = self
            .pending_restore()?
            .ok_or_else(|| "恢复意向不存在".to_string())?;
        let point = if committed {
            intent.target_point.as_str()
        } else {
            intent.undo_point.as_str()
        };
        let count = self.restore(point)?;
        self.finish_restore(&intent);
        Ok(count)
    }

    fn manifest_path(&self, point: &str) -> PathBuf {
        self.root.join(point).join("manifest.json")
    }

    fn read_manifest(&self, point: &str) -> Option<SnapshotManifest> {
        let text = std::fs::read_to_string(self.manifest_path(point)).ok()?;
        serde_json::from_str(&text).ok()
    }

    fn write_manifest(&self, point: &str, manifest: &SnapshotManifest) -> Result<(), String> {
        let text = serde_json::to_string_pretty(manifest)
            .map_err(|error| format!("序列化快照 manifest 失败: {error}"))?;
        write_atomic(&self.manifest_path(point), text.as_bytes())
            .map_err(|error| format!("写入快照 manifest 失败: {error}"))
    }

    fn restore_intent_path(&self) -> PathBuf {
        self.root.join("restore-intent.json")
    }

    fn write_restore_intent(&self, intent: &RestoreIntent) -> Result<(), String> {
        let text = serde_json::to_string(intent)
            .map_err(|error| format!("序列化恢复意向失败: {error}"))?;
        std::fs::create_dir_all(&self.root)
            .map_err(|error| format!("创建快照目录失败: {error}"))?;
        write_atomic(&self.restore_intent_path(), text.as_bytes())
            .map_err(|error| format!("写入恢复意向失败: {error}"))
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    {
        use std::io::Write;
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp, path)
}

/// 内核的出口：本轮首次编辑时开点、同文件存一次由内核保证，这里只管存
impl EditSnapshotStore for SnapshotStore {
    fn open_point(&self) -> Option<String> {
        SnapshotStore::open_point(self)
    }

    fn save_file(&self, point: &str, path: &Path) -> bool {
        SnapshotStore::save_file(self, point, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 开点 → 存两文件 → 列表 → 恢复：内容逐字节还原；
    /// 恢复前状态另存（撤销自身可撤销）由调用方（Session::rewind）编排
    #[test]
    fn snapshot_roundtrip() {
        // 快照落在数据根下（session_dir），先把它指到临时目录
        crate::tests::init_test_data_root();
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let sid = format!("test-snap-{nonce}");
        let store = SnapshotStore::new(&sid);
        let dir = tempfile::tempdir().expect("系统临时目录不可用");
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        std::fs::write(&a, "original-a").unwrap();
        std::fs::write(&b, "original-b").unwrap();

        let point = store.open_point().expect("开点");
        assert!(store.save_file(&point, &a));
        assert!(store.save_file(&point, &b));
        assert!(
            store.save_file(&point, &dir.path().join("missing.txt")),
            "缺失也是可恢复状态"
        );

        let list = store.list_points();
        assert!(list.iter().any(|(id, _)| id == &point));
        let manifest = &list.iter().find(|(id, _)| id == &point).unwrap().1;
        assert_eq!(manifest.files.len(), 3);
        assert!(
            manifest
                .files
                .iter()
                .any(|entry| entry.path.ends_with("missing.txt") && !entry.existed)
        );

        // 改动后恢复 → 原文回来
        std::fs::write(&a, "changed-a").unwrap();
        std::fs::write(&b, "changed-b").unwrap();
        let n = store.restore(&point).expect("恢复");
        assert_eq!(n, 3);
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "original-a");
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "original-b");

        // 快照目录在用例自己的数据根下，与别的用例互不相干；顺手收掉
        std::fs::remove_dir_all(wem_layout::session_dir(&sid)).ok();
    }
}
