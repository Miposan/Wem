//! 知识库：若干个打开着的工作空间。每个工作空间一把锁，一个盯着它文件夹的监听。
//!
//! 工作空间是一个文件夹加它的 .wem，在 wem-knowledge 里，哪个文件夹都能打开成工作空间。
//! 打开过的记在数据目录的一份清单里，重启之后照着它再打开一遍。
//!
//! 工作空间自己不管并发：同一个工作空间同一时间只能有一个调用方在改。所以每个工作空间配一把锁，
//! 谁来改都从这把锁走。只读的事拿工作空间就走，不等锁：只碰索引和读文件的事才可以这样。
//!
//! 文件夹被人直接改了的时候，监听叫这里重新扫一遍。变了和消失了的文档各发一条事件，
//! 由 broadcaster 转成发给全部连接的通知。
//! 自己保存引起的文件变化不会发事件：存盘的时候索引已经跟着更新，扫描发现没有东西变了。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use notify::Watcher;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use wem_knowledge::workspace::{Workspace, WorkspaceError};
use wem_protocol::knowledge::WorkspaceInfo;

/// 文件变了之后等这么久再扫。编辑器存一次盘会连着触发好几个事件，等它们停下来。
const DEBOUNCE: Duration = Duration::from_millis(300);

/// 事件通道能攒多少条。没有人在收的时候，攒满了就丢最旧的。
const EVENT_CAPACITY: usize = 64;

/// 句柄的前缀，后面跟序号：s1、s2。每打开一个新的工作空间，序号加一。
const HANDLE_PREFIX: &str = "s";

// ─── 事件 ────────────────────────────────────────────────────────

/// 知识库里发生的事。接口处理完一次改动会发一条，监听扫出变化也会发。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KnowledgeEvent {
    /// 一个工作空间里的一篇文档变了：新建、改标题、换了文件夹、改了内容。正开着它的界面
    /// 该重新拉它。
    Changed { workspace: String, doc_id: String },
    /// 一个工作空间里的一篇文档被删了。
    Deleted { workspace: String, doc_id: String },
    /// 打开或关闭了一个工作空间。收到的界面重新列一遍。
    WorkspacesChanged,
}

// ─── 错误 ────────────────────────────────────────────────────────

/// 打开一个文件夹成为工作空间失败。
#[derive(Debug, thiserror::Error)]
pub(crate) enum OpenError {
    #[error("打开 {path} 失败: {source}")]
    Workspace {
        path: PathBuf,
        #[source]
        // 工作空间的错误带着路径和底层错误，个头大，装进盒子再传
        source: Box<WorkspaceError>,
    },
    #[error("监听不了 {path}: {source}")]
    Watch {
        path: PathBuf,
        #[source]
        source: notify::Error,
    },
}

// ─── 清单 ────────────────────────────────────────────────────────

/// 打开过的工作空间的清单，落在数据目录的 workspaces.json。
#[derive(Serialize, Deserialize)]
struct Registry {
    workspaces: Vec<PathBuf>,
}

// ─── 知识库 ──────────────────────────────────────────────────────

pub(crate) struct Knowledge {
    /// 打开着的工作空间，按句柄排。
    workspaces: Mutex<BTreeMap<String, Arc<OpenWorkspace>>>,
    /// 下一个句柄的序号。
    next: AtomicU64,
    /// 清单在哪。每次打开或关闭工作空间都把它重写一遍。
    registry_path: PathBuf,
    events: broadcast::Sender<KnowledgeEvent>,
}

/// 一个打开着的工作空间：它的句柄和锁，还有盯着它文件夹的监听。
pub(crate) struct OpenWorkspace {
    info: WorkspaceInfo,
    workspace: Arc<Workspace>,
    /// 改文档的走这把锁。只读的拿工作空间就走。
    gate: Mutex<()>,
    /// 监听器放手就停。放在这里是为了让它活到这个工作空间被关掉。
    watcher: Mutex<Option<notify::RecommendedWatcher>>,
}

impl Knowledge {
    /// daemon 启动时调用：照着清单把打开过的工作空间再打开一遍。
    ///
    /// 清单读不了，或者清单里的文件夹这会儿打不开，都记一条警告接着起。清单不动它们，
    /// 下次启动还在试。
    pub(crate) fn load(registry_path: &Path) -> Arc<Self> {
        let roots = read_registry(registry_path);
        // 通道不依赖运行时，建在这里；后面的监听要起任务，得在运行时里调
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        let knowledge = Arc::new(Self {
            workspaces: Mutex::new(BTreeMap::new()),
            next: AtomicU64::new(1),
            registry_path: registry_path.to_path_buf(),
            events,
        });
        for root in &roots {
            if let Err(error) = knowledge.open_inner(root) {
                tracing::warn!(%error, "清单里的这个工作空间打不开，下一次启动再试");
            }
        }
        knowledge
    }

    /// 打开一个文件夹成为工作空间。这个文件夹已经打开着的话，交回原来的句柄。
    pub(crate) fn open(&self, root: &Path) -> Result<WorkspaceInfo, OpenError> {
        let info = self.open_inner(root)?;
        self.persist();
        self.announce(KnowledgeEvent::WorkspacesChanged);
        Ok(info)
    }

    /// 在一个文件夹里初始化工作空间，然后打开它。已经初始化过就直接打开。
    pub(crate) fn init(&self, root: &Path) -> Result<WorkspaceInfo, OpenError> {
        let info = self.init_inner(root)?;
        self.persist();
        self.announce(KnowledgeEvent::WorkspacesChanged);
        Ok(info)
    }

    /// 不再打开一个工作空间。文件夹一个字节不动。交回它原来在不在。
    pub(crate) fn close(&self, handle: &str) -> bool {
        let removed = self
            .workspaces
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(handle)
            .is_some();
        if removed {
            self.persist();
            self.announce(KnowledgeEvent::WorkspacesChanged);
        }
        removed
    }

    /// 打开着的工作空间，按文件夹的路径排。
    pub(crate) fn list(&self) -> Vec<WorkspaceInfo> {
        let mut workspaces: Vec<WorkspaceInfo> = self
            .workspaces
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .map(|opened| opened.info.clone())
            .collect();
        workspaces.sort_by(|a, b| a.root.cmp(&b.root));
        workspaces
    }

    /// 按句柄找打开着的工作空间。找不到是句柄不对，比如这个工作空间已经被关掉。
    pub(crate) fn opened(&self, handle: &str) -> Option<Arc<OpenWorkspace>> {
        self.workspaces
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(handle)
            .cloned()
    }

    /// 订阅变更。收的人慢了会丢掉几条，丢掉的那几条已经过时，重新拉一次就对。
    pub(crate) fn subscribe(&self) -> broadcast::Receiver<KnowledgeEvent> {
        self.events.subscribe()
    }

    /// 告诉所有连接：一篇文档变了，被删了，或者工作空间的列表变了。
    pub(crate) fn announce(&self, event: KnowledgeEvent) {
        // 没有人订阅时发送会报错，那不是需要处理的事
        let _ = self.events.send(event);
    }

    /// 重新扫一遍一个工作空间，把变化发出去。用例直接调它，不去等真实的文件事件；
    /// 监听走的是另一条路，直接调 scan_and_announce。这个工作空间已经被关掉就什么都不做。
    #[cfg(test)]
    pub(crate) fn rescan(&self, handle: &str) {
        let Some(opened) = self.opened(handle) else {
            return;
        };
        scan_and_announce(&opened, &self.events, handle);
    }

    /// 打开一个文件夹，扫一遍，开始监听，放进表里。已经打开着同一个文件夹的，交回它。
    fn open_inner(&self, root: &Path) -> Result<WorkspaceInfo, OpenError> {
        self.open_with(Workspace::open, root)
    }

    /// 初始化一个文件夹成工作空间，后面照打开那条路走。
    fn init_inner(&self, root: &Path) -> Result<WorkspaceInfo, OpenError> {
        self.open_with(Workspace::init, root)
    }

    /// 拿到工作空间（打开或初始化由调用方给的那个函数决定），扫一遍、起监听、进表。
    fn open_with(
        &self,
        acquire: fn(&Path) -> Result<Workspace, WorkspaceError>,
        root: &Path,
    ) -> Result<WorkspaceInfo, OpenError> {
        let workspace = acquire(root)
            .map(Arc::new)
            .map_err(|source| OpenError::Workspace {
                path: root.to_path_buf(),
                source: Box::new(source),
            })?;
        if let Some(opened) = self.by_root(workspace.root()) {
            return Ok(opened.info.clone());
        }
        workspace.scan().map_err(|source| OpenError::Workspace {
            path: root.to_path_buf(),
            source: Box::new(source),
        })?;
        let number = self.next.fetch_add(1, Ordering::Relaxed);
        let name = workspace
            .root()
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let info = WorkspaceInfo {
            id: format!("{HANDLE_PREFIX}{number}"),
            root: workspace.root().to_string_lossy().into_owned(),
            name,
        };
        let opened = Arc::new(OpenWorkspace {
            info: info.clone(),
            workspace,
            gate: Mutex::new(()),
            watcher: Mutex::new(None),
        });
        self.watch(&opened)?;
        self.workspaces
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(info.id.clone(), opened);
        Ok(info)
    }

    /// 这个文件夹是不是已经打开着。
    fn by_root(&self, root: &Path) -> Option<Arc<OpenWorkspace>> {
        self.workspaces
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .find(|opened| opened.workspace.root() == root)
            .cloned()
    }

    /// 把打开着的工作空间写回清单。先写临时文件再改名，写坏了也不毁原来那一份。
    fn persist(&self) {
        let workspaces: Vec<PathBuf> = self
            .workspaces
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .map(|opened| opened.workspace.root().to_path_buf())
            .collect();
        let temporary = self.registry_path.with_extension("json.tmp");
        let write = || -> Result<(), Box<dyn std::error::Error>> {
            let text = serde_json::to_string_pretty(&Registry { workspaces })?;
            std::fs::write(&temporary, text)?;
            std::fs::rename(&temporary, &self.registry_path)?;
            Ok(())
        };
        if let Err(error) = write() {
            tracing::warn!(%error, "写不了工作空间的清单，下一次增删工作空间时再写");
        }
    }

    /// 开始监听一个工作空间的文件夹。文件一变，防抖之后重新扫一遍。
    fn watch(&self, opened: &Arc<OpenWorkspace>) -> Result<(), OpenError> {
        let root = opened.workspace.root().to_path_buf();
        // 监听的回调在它自己的线程里跑，经通道转给异步任务，防抖在那里做
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let mut watcher = notify::recommended_watcher(move |_| {
            let _ = tx.send(());
        })
        .map_err(|source| OpenError::Watch {
            path: root.clone(),
            source,
        })?;
        watcher
            .watch(&root, notify::RecursiveMode::Recursive)
            .map_err(|source| OpenError::Watch {
                path: root.clone(),
                source,
            })?;
        *opened
            .watcher
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(watcher);

        // 任务不抓着工作空间，只留一个弱引用。工作空间被关掉时监听器跟着放手，这条通道就关了，
        // 任务到这里结束，不会把一个已经关掉的工作空间一直留在内存里
        let weak = Arc::downgrade(opened);
        let events = self.events.clone();
        let handle = opened.info.id.clone();
        tokio::spawn(async move {
            while rx.recv().await.is_some() {
                // 第一条事件到了先不扫，把紧接着来的一批都等出来，等它们停下来
                while let Ok(Some(())) = tokio::time::timeout(DEBOUNCE, rx.recv()).await {}
                // 等的这一会儿工作空间被关掉了，就不用再扫
                if let Some(opened) = weak.upgrade() {
                    scan_and_announce(&opened, &events, &handle);
                }
            }
        });
        Ok(())
    }
}

impl OpenWorkspace {
    /// 改文档的入口：拿着这个工作空间的锁做。闭包返回之前不要跨 await 持有它，这把锁是阻塞的。
    pub(crate) fn edit<T>(
        &self,
        use_it: impl FnOnce(&Workspace) -> Result<T, WorkspaceError>,
    ) -> Result<T, WorkspaceError> {
        // 锁被毒住，是别的线程拿着它的时候 panic 了。工作空间没有会被改坏的内部状态，
        // 每个方法都是读文件、写文件、动索引，接着用是安全的
        let _gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        use_it(&self.workspace)
    }

    /// 只读地拿工作空间。只碰索引和读文件的事才可以从这里走，不然就和一个正在改文档的人撞上。
    /// 取块的悬浮预览、读资源的字节走它。
    pub(crate) fn read(&self) -> &Workspace {
        &self.workspace
    }
}

/// 重新扫一遍一个工作空间，把变化发出去。
fn scan_and_announce(
    opened: &Arc<OpenWorkspace>,
    events: &broadcast::Sender<KnowledgeEvent>,
    handle: &str,
) {
    let scan = match opened.edit(Workspace::scan) {
        Ok(scan) => scan,
        Err(error) => {
            tracing::warn!(%error, "扫描工作空间失败，索引可能落后于磁盘");
            return;
        }
    };
    for path in &scan.duplicates {
        tracing::warn!(path, "同一篇文档出现在两个文件里，这一个没有进索引",);
    }
    for broken in &scan.broken {
        tracing::warn!(path = %broken.path, %broken.error, "这个包打不开，跳过了");
    }
    for doc_id in scan.indexed.into_iter().chain(scan.relocated) {
        // 没有人订阅时发送会报错，那不是需要处理的事
        let _ = events.send(KnowledgeEvent::Changed {
            workspace: handle.to_string(),
            doc_id,
        });
    }
    for doc_id in scan.removed {
        let _ = events.send(KnowledgeEvent::Deleted {
            workspace: handle.to_string(),
            doc_id,
        });
    }
}

/// 读清单。文件不在，或者读出来不是清单的样子，都当作一个工作空间都没打开过。
fn read_registry(path: &Path) -> Vec<PathBuf> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            tracing::warn!(%error, "工作空间的清单读不了，先当一个工作空间都没打开过");
            return Vec::new();
        }
    };
    match serde_json::from_str::<Registry>(&text) {
        Ok(registry) => registry.workspaces,
        Err(error) => {
            tracing::warn!(%error, "工作空间的清单不是它该有的样子，先当一个工作空间都没打开过");
            Vec::new()
        }
    }
}
