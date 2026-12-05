//! 文件修改追踪——Session 内按 agent 隔离，记录最后操作文件时的内容指纹。
//!
//! read_file 与编辑类工具执行后调用 touch 记录内容指纹；
//! write_file / apply_patch 执行前调用 verify 检查文件是否被外部改过。
//! 不一致 = 文件被外部修改 → 拒绝编辑，要求重新读取。
//!
//! 按 (agent_id, 归一化路径) 做 key——Session 由所属实例隔离。
//! 归一化是必须的：同一个文件会被写成 L:/a/b.rs、L:\a\b.rs、相对路径
//! 等多种形态，裸 PathBuf 比较会把它们当成三个文件，导致「明明读过却报
//! has not been read」（历史数据分析里 65 次这类失败中有 16 次可证明是
//! 路径写法差异）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// 一条文件指纹：哪个 agent、哪个归一化路径、内容指纹与字节数。
/// 持久化的形状由存储出口的实现定（FingerprintStore），内核只产出这份事实
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackedFile {
    pub agent: String,
    pub path: PathBuf,
    pub hash: u64,
    pub size: u64,
}

/// 指纹的持久化出口：内核只产出「当前全部指纹」，存哪、存不存由业务定
///（数据根下的 json、不存、别的库都行）。为什么要有它：只在内存里时，
/// daemon 重启（客户端全断 10 秒后退休）就把「读过/写过哪些文件」忘光，
/// 重启后同一批文件全部回到「未读过」，补丁被 NotRead 硬拒——纯摩擦。
/// 指纹按内容算，跨重启的旧记录不会误放行：内容对不上照样 Modified
pub trait FingerprintStore: Send + Sync {
    /// 读回上次留下的全部指纹（没有存过就是空）
    fn load(&self) -> Vec<TrackedFile>;
    /// 写穿（整份替换）。best-effort：持久化只是省一次重读，失败不能反过来挡编辑
    fn save(&self, files: &[TrackedFile]);
}

/// 内容指纹：决定「文件内容是否真的变了」，与时间戳无关。
/// 编辑器重写同样内容、git checkout、格式化工具原样回写都会刷新 mtime，
/// 但内容没变——把它们当成「被改过」是纯误报
pub fn content_hash(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// 单个 Session 内的文件内容追踪器（按 agent 隔离）。
/// 由 ExecutionResources 持有，通过 ToolContext 注入每次工具调用。
pub struct FileReadTracker {
    /// (agent_id, 归一化路径) → (内容指纹, 字节数)
    /// 判据只有内容指纹；字节数只用于报错时说明差了多少
    files: Mutex<HashMap<(String, PathBuf), (u64, u64)>>,
    /// 持久化出口（None = 纯内存）
    store: Option<Arc<dyn FingerprintStore>>,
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
            store: None,
        }
    }

    /// 持久化实例：启动时从存储出口读回历史指纹，touch/clear 写穿
    pub fn persistent(store: Arc<dyn FingerprintStore>) -> Self {
        let files = store
            .load()
            .into_iter()
            .map(|e| ((e.agent, e.path), (e.hash, e.size)))
            .collect();
        Self {
            files: Mutex::new(files),
            store: Some(store),
        }
    }

    /// 记录文件最后一次被 agent 读过 / 写时的内容指纹。
    pub fn touch(&self, agent_id: &str, path: &Path, working_dir: &Path, size: u64, hash: u64) {
        let mut files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        files.insert(
            (agent_id.to_string(), path_key(path, working_dir)),
            (hash, size),
        );
        self.save(&files);
    }

    /// 删除成功后清掉追踪条目：留下的指纹描述的是已不存在的文件，
    /// 同路径被重建后它会把「从未读过」误判成「被外部改过」。
    pub fn clear(&self, agent_id: &str, path: &Path, working_dir: &Path) {
        let mut files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        files.remove(&(agent_id.to_string(), path_key(path, working_dir)));
        self.save(&files);
    }

    /// 验证文件自上次这个 agent 操作后是否未被外部修改。
    ///
    /// 返回 Ok(()) = 安全，可以编辑。
    /// 返回 Err(VerifyError) = 从未读过 / 被外部改过——两种要区别对待：
    /// 整文件覆盖（write_file）一律拒绝；按上下文匹配的 apply_patch 只需刷新
    pub fn verify(
        &self,
        agent_id: &str,
        path: &Path,
        working_dir: &Path,
        current_size: u64,
        current_hash: u64,
    ) -> Result<(), VerifyError> {
        let mut files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        match files.get_mut(&(agent_id.to_string(), path_key(path, working_dir))) {
            None => Err(VerifyError::NotRead),
            // 内容指纹一致：放行并刷新字节数（大小变了、内容没变的情况不存在，
            // 这里只是让报错信息里的基线保持最新）
            Some(entry) if entry.0 == current_hash => {
                *entry = (current_hash, current_size);
                Ok(())
            }
            Some((_, recorded_size)) => Err(VerifyError::Modified {
                recorded: *recorded_size,
                current: current_size,
            }),
        }
    }

    /// 写穿（best-effort）：持久化只是省一次重读，失败不能反过来挡编辑
    fn save(&self, files: &HashMap<(String, PathBuf), (u64, u64)>) {
        let Some(store) = &self.store else {
            return;
        };
        let entries: Vec<TrackedFile> = files
            .iter()
            .map(|((agent, path), (hash, size))| TrackedFile {
                agent: agent.clone(),
                path: path.clone(),
                hash: *hash,
                size: *size,
            })
            .collect();
        store.save(&entries);
    }
}

/// 编辑守卫的两种拒绝原因。分开是因为处置不同：整文件覆盖必须拒绝，
/// 按上下文匹配的补丁则只需刷新指纹（补丁自己会判断上下文对不对）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyError {
    /// 本 agent 从未读过这个文件
    NotRead,
    /// 读后被外部改过（格式化工具重写、别的 agent 动过）
    Modified { recorded: u64, current: u64 },
}

impl std::fmt::Display for VerifyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRead => write!(
                f,
                "File has not been read by this agent. Use read_file first to see current content."
            ),
            Self::Modified { recorded, current } => write!(
                f,
                "File has been modified since last read (size {recorded} → {current} bytes). \
                 Re-read it with read_file before editing."
            ),
        }
    }
}

/// 归一化路径 key：同一文件的不同写法必须落成同一个 key。
///
/// - 相对路径按会话工作目录补全（模型两种写法都可能给出）
/// - 分隔符统一为 '/'，折叠重复分隔符，去掉末尾分隔符
/// - Windows 大小写不敏感：整体小写化（盘符与目录都按小写比）
pub(crate) fn path_key(path: &Path, working_dir: &Path) -> PathBuf {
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
        tracker.touch("main", &path, cwd, 7, 42);
        tracker.touch("sub", &path, cwd, 7, 42);

        assert!(tracker.verify("main", &path, cwd, 7, 42).is_ok());
        assert!(tracker.verify("sub", &path, cwd, 7, 42).is_ok());
        assert!(tracker.verify("other", &path, cwd, 7, 42).is_err());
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

    /// 内容指纹变了才算被改；时间戳刷新但内容相同（size 也可能不变）放行
    #[test]
    fn content_change_marks_modified() {
        let tracker = FileReadTracker::new();
        let cwd = Path::new("/work");
        let path = PathBuf::from("a.rs");
        tracker.touch("main", &path, cwd, 10, 100);
        assert!(tracker.verify("main", &path, cwd, 10, 100).is_ok());
        // 内容指纹一致：放行（编辑器重写 / git checkout 的典型情形）
        assert!(tracker.verify("main", &path, cwd, 10, 100).is_ok());
        // 内容变了：拒绝，并把大小变化写进提示
        let err = tracker.verify("main", &path, cwd, 12, 200).unwrap_err();
        assert!(
            matches!(
                err,
                VerifyError::Modified {
                    recorded: 10,
                    current: 12
                }
            ),
            "{err:?}"
        );
        assert!(err.to_string().contains("size 10 → 12"), "{err}");
    }

    /// 删除后条目必须消失：外部重建同路径文件时按「未读过」处理，
    /// 而不是拿着旧指纹报「被外部改过」
    #[test]
    fn clear_removes_the_entry() {
        let tracker = FileReadTracker::new();
        let cwd = Path::new("/work");
        let path = PathBuf::from("gone.txt");
        tracker.touch("main", &path, cwd, 7, 42);
        tracker.clear("main", &path, cwd);

        let err = tracker.verify("main", &path, cwd, 7, 42).unwrap_err();
        assert_eq!(err, VerifyError::NotRead);
        assert!(err.to_string().contains("has not been read"), "{err}");
    }

    /// 内存出口：记下最近一次写穿的整份指纹，load 原样交回
    #[derive(Default)]
    struct MemoryStore(Mutex<Vec<TrackedFile>>);

    impl FingerprintStore for MemoryStore {
        fn load(&self) -> Vec<TrackedFile> {
            self.files()
        }

        fn save(&self, files: &[TrackedFile]) {
            *self.0.lock().unwrap_or_else(|e| e.into_inner()) = files.to_vec();
        }
    }

    impl MemoryStore {
        fn files(&self) -> Vec<TrackedFile> {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
        }
    }

    /// 持久化往返：touch 写穿到存储出口，新实例（模拟 daemon 重启）从同一出口
    /// 读回后 verify 仍然放行——「自己编辑过的文件自己应该知道」跨重启成立
    #[test]
    fn persistence_survives_restart() {
        let store = Arc::new(MemoryStore::default());

        let first = FileReadTracker::persistent(store.clone());
        let cwd = Path::new("/work");
        let path = PathBuf::from("a.rs");
        first.touch("main", &path, cwd, 10, 100);
        drop(first);
        assert_eq!(
            store.files(),
            vec![TrackedFile {
                agent: "main".into(),
                path: path_key(&path, cwd),
                hash: 100,
                size: 10,
            }],
            "写穿的是整份指纹（归一化路径）"
        );

        let second = FileReadTracker::persistent(store);
        assert!(
            second.verify("main", &path, cwd, 10, 100).is_ok(),
            "重启后同指纹应放行"
        );
        // 内容变了照样 Modified——持久化不放松判据
        assert!(matches!(
            second.verify("main", &path, cwd, 12, 200),
            Err(VerifyError::Modified { .. })
        ));
    }
}
