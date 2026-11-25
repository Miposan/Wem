//! 盯文件夹：文件一变，防抖之后重扫一遍，把变化发出去。

use std::sync::{Arc, PoisonError};
use std::time::Duration;

use notify::Watcher;
use tokio::sync::broadcast;
use wem_knowledge::workspace::Workspace;

use super::events::KnowledgeEvent;
use super::workspaces::{Knowledge, OpenError, OpenWorkspace};

/// 文件变了之后等这么久再扫。编辑器存一次盘会连着触发好几个事件，等它们停下来。
const DEBOUNCE: Duration = Duration::from_millis(300);

impl Knowledge {
    /// 重新扫一遍一个工作空间，把变化发出去。用例直接调它，不去等真实的文件事件；
    /// 监听走的是另一条路，直接调 scan_and_announce。这个工作空间已经被关掉就什么都不做。
    #[cfg(test)]
    pub(crate) fn rescan(&self, handle: &str) {
        let Some(opened) = self.opened(handle) else {
            return;
        };
        scan_and_announce(&opened, &self.events, handle);
    }

    /// 开始监听一个工作空间的文件夹。文件一变，防抖之后重新扫一遍。
    pub(super) fn watch(&self, opened: &Arc<OpenWorkspace>) -> Result<(), OpenError> {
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
