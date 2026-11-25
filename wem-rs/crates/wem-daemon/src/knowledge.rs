//! 知识库：一个空间，一把锁，一个盯着文件夹的监听。
//!
//! 空间是文档唯一的写入口，在 wem-knowledge 里。空间自己不管并发：同一个空间同一时间
//! 只能有一个调用方在改。所以这里把它放进一把锁，谁来用都从这把锁走。
//!
//! 文件夹被人直接改了的时候，监听叫这里重新扫一遍。变了和消失了的文档各发一条事件，
//! 由 broadcaster 转成发给全部连接的通知。
//! 自己保存引起的文件变化不会发事件：存盘的时候索引已经跟着更新，扫描发现没有东西变了。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use notify::Watcher;
use tokio::sync::broadcast;
use wem_knowledge::index::IndexStore;
use wem_knowledge::space::{Space, SpaceError};

/// 文件变了之后等这么久再扫。编辑器存一次盘会连着触发好几个事件，等它们停下来。
const DEBOUNCE: Duration = Duration::from_millis(300);

/// 事件通道能攒多少条。没有人在收的时候，攒满了就丢最旧的。
const EVENT_CAPACITY: usize = 64;

// ─── 事件 ────────────────────────────────────────────────────────

/// 知识库里发生的事。接口处理完一次改动会发一条，监听扫出变化也会发。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum KnowledgeEvent {
    /// 一篇文档变了：新建、改标题、换了文件夹、改了内容。正开着它的界面该重新拉它。
    Changed(String),
    /// 一篇文档被删了。
    Deleted(String),
}

// ─── 错误 ────────────────────────────────────────────────────────

/// 打开知识库失败。
#[derive(Debug, thiserror::Error)]
pub(crate) enum OpenError {
    #[error("建不了空间目录 {path}: {source}")]
    CreateRoot {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Scan(#[from] SpaceError),
    #[error("监听不了空间目录 {path}: {source}")]
    Watch {
        path: PathBuf,
        #[source]
        source: notify::Error,
    },
}

// ─── 知识库 ──────────────────────────────────────────────────────

pub(crate) struct Knowledge {
    /// 空间放在 Arc 上：改文档的走锁，只读的拿一个句柄就走，见 space。
    space: Mutex<Arc<Space>>,
    /// 只读的事走它，不进空间的锁。列文档、搜正文都只碰索引。
    index: IndexStore,
    events: broadcast::Sender<KnowledgeEvent>,
    /// 监听器放手就停。放在这里是为了让它活过整个进程。
    watcher: Mutex<Option<notify::RecommendedWatcher>>,
}

impl Knowledge {
    /// 打开一个空间。目录不在就建，扫一遍让索引和磁盘对齐，再开始监听它。
    pub(crate) fn open(root: &Path, index: IndexStore) -> Result<Arc<Self>, OpenError> {
        std::fs::create_dir_all(root).map_err(|source| OpenError::CreateRoot {
            path: root.to_path_buf(),
            source,
        })?;
        let space = Space::new(root, index.clone());
        let space = Arc::new(space);
        space.scan()?;
        let (events, _) = broadcast::channel(EVENT_CAPACITY);
        let knowledge = Arc::new(Self {
            space: Mutex::new(space),
            index,
            events,
            watcher: Mutex::new(None),
        });
        knowledge.watch(root)?;
        Ok(knowledge)
    }

    /// 用一下空间。闭包返回之前不要跨 await 持有它，这把锁是阻塞的。
    pub(crate) fn with_space<T>(
        &self,
        use_it: impl FnOnce(&Space) -> Result<T, SpaceError>,
    ) -> Result<T, SpaceError> {
        // 锁被毒住，是别的线程拿着它的时候 panic 了。空间没有会被改坏的内部状态，
        // 每个方法都是读文件、写文件、动索引，接着用是安全的
        let space = self.space.lock().unwrap_or_else(PoisonError::into_inner);
        use_it(&space)
    }

    /// 只读地用空间：拿一个共享句柄就走，不等空间的锁。只碰索引和读文件的事才可以从
    /// 这里走，不然就和一个正在改文档的人撞上。取块的悬浮预览、读资源的字节走它。
    pub(crate) fn space(&self) -> Arc<Space> {
        Arc::clone(&self.space.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// 只读索引。列文档、搜正文这些不碰文件夹的事从这里走，不用等空间的锁。
    pub(crate) fn index(&self) -> &IndexStore {
        &self.index
    }

    /// 订阅变更。收的人慢了会丢掉几条，丢掉的那几条已经过时，重新拉一次就对。
    pub(crate) fn subscribe(&self) -> broadcast::Receiver<KnowledgeEvent> {
        self.events.subscribe()
    }

    /// 告诉所有连接：一篇文档变了，或者被删了。
    pub(crate) fn announce(&self, event: KnowledgeEvent) {
        // 没有人订阅时发送会报错，那不是需要处理的事
        let _ = self.events.send(event);
    }

    /// 重新扫一遍空间，把变化发出去。监听到文件变化时调用；用例也直接调它，
    /// 不去等真实的文件事件。
    pub(crate) fn rescan(&self) {
        let scan = match self.with_space(Space::scan) {
            Ok(scan) => scan,
            Err(error) => {
                tracing::warn!(%error, "扫描空间失败，索引可能落后于磁盘");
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
            self.announce(KnowledgeEvent::Changed(doc_id));
        }
        for doc_id in scan.removed {
            self.announce(KnowledgeEvent::Deleted(doc_id));
        }
    }

    /// 开始监听空间文件夹。文件一变，防抖之后重新扫一遍。
    fn watch(self: &Arc<Self>, root: &Path) -> Result<(), OpenError> {
        // 监听的回调在它自己的线程里跑，经通道转给异步任务，防抖在那里做
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let mut watcher = notify::recommended_watcher(move |_| {
            let _ = tx.send(());
        })
        .map_err(|source| OpenError::Watch {
            path: root.to_path_buf(),
            source,
        })?;
        watcher
            .watch(root, notify::RecursiveMode::Recursive)
            .map_err(|source| OpenError::Watch {
                path: root.to_path_buf(),
                source,
            })?;
        *self.watcher.lock().unwrap_or_else(PoisonError::into_inner) = Some(watcher);

        let knowledge = Arc::clone(self);
        tokio::spawn(async move {
            while rx.recv().await.is_some() {
                // 第一条事件到了先不扫，把紧接着来的一批都等出来，等它们停下来
                while let Ok(Some(())) = tokio::time::timeout(DEBOUNCE, rx.recv()).await {}
                knowledge.rescan();
            }
        });
        Ok(())
    }
}
