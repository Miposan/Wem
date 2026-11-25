//! 扫描一遍，让索引和磁盘对齐。每一步走哪条路，规则写在入口的说明里。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::index::{DocEntry, FileFacts};
use crate::wemd::{EXTENSION, Package};

use super::WorkspaceError;
use super::open::{META_DIR, Workspace};

/// 一次扫描的结果。调用方拿它记日志，测试拿它核对每一步走了哪条路。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scan {
    /// 新建或重建了索引的文档。
    pub indexed: Vec<String>,
    /// 换了路径、正文没变的文档。
    pub relocated: Vec<String>,
    /// 时间或大小变了、正文没变的文档。
    pub touched: Vec<String>,
    /// 从工作空间里消失的文档。
    pub removed: Vec<String>,
    /// 同一篇文档出现在两个文件里。记下没被采用的那个文件的路径，它不进索引。
    pub duplicates: Vec<String>,
    /// 打不开的包。跳过了，索引里它原来的行不动。
    pub broken: Vec<BrokenPackage>,
    /// 什么都没变、没有被打开的文件数。
    pub unchanged: usize,
}

/// 一个打不开的包：路径，和打不开的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokenPackage {
    pub path: String,
    pub error: String,
}

impl Workspace {
    /// 扫描整个工作空间，让索引和磁盘对齐。
    ///
    /// 每次都过一遍文件名、时间和大小。没变的文件不会被打开，
    /// 所以代价和文件数成正比，和内容的大小无关。
    pub fn scan(&self) -> Result<Scan, WorkspaceError> {
        let mut scan = Scan::default();
        let mut seen = BTreeSet::new();
        for (absolute, relative) in self.packages()? {
            let path = relative_string(&relative);
            let facts = file_facts(&absolute)?;
            let at_path = self.index.doc_by_path(&path)?;
            if let Some(known) = &at_path
                && known.mtime_ms == facts.mtime_ms
                && known.size == facts.size
            {
                scan.unchanged += 1;
                seen.insert(known.doc_id.clone());
                continue;
            }
            let rows = match self
                .load(&absolute, &path)
                .and_then(|package| self.rows(&package, &path))
            {
                Ok(rows) => rows,
                Err(error) => {
                    // 读不出来的包跳过，别的文档照常进索引。它登记在案的那一篇的行留着不动：
                    // 文件可能是别的工具正在写，监听一会儿还会再扫一遍；现在删掉的话，
                    // 这篇文档会在界面上先消失再出现
                    if let Some(known) = &at_path {
                        seen.insert(known.doc_id.clone());
                    }
                    scan.broken.push(BrokenPackage {
                        path: path.clone(),
                        error: error.to_string(),
                    });
                    continue;
                }
            };
            let doc_id = rows.doc_id.clone();
            let same_text = |known: &DocEntry| known.entry_hash == rows.content_hash;
            let registered_elsewhere = self
                .index
                .doc_by_id(&doc_id)?
                .filter(|known| known.path != path);
            if at_path
                .as_ref()
                .is_some_and(|known| known.doc_id == doc_id && same_text(known))
            {
                // 还在原来的路径上，只是被重新存了一次，内容没变
                self.index.relocate(&doc_id, &path, facts)?;
                scan.touched.push(doc_id.clone());
            } else if registered_elsewhere
                .as_ref()
                .is_some_and(|known| self.root.join(&known.path).exists())
            {
                // 同一篇文档出现在两个文件里。认登记在案的那个还在的，这一个当副本。
                // 不看正文哈希：改名时旧文件没删掉，两边只差标题，哈希必然不一样；
                // 按哈希判断的话，每扫一遍，索引都会在两个路径之间来回改
                scan.duplicates.push(path.clone());
                seen.insert(doc_id);
                continue;
            } else if registered_elsewhere.as_ref().is_some_and(same_text) {
                // 这一篇原来登记在别的路径上：文件被改名或移动了
                self.index.relocate(&doc_id, &path, facts)?;
                scan.relocated.push(doc_id.clone());
            } else {
                self.index.replace(&rows, &path, facts)?;
                scan.indexed.push(doc_id.clone());
            }
            seen.insert(doc_id);
        }
        for known in self.index.docs()? {
            if !seen.contains(&known.doc_id) {
                self.index.remove(&known.doc_id)?;
                scan.removed.push(known.doc_id);
            }
        }
        Ok(scan)
    }

    /// 工作空间里的全部文档包：绝对路径，和相对工作空间根的路径。按相对路径排。
    fn packages(&self) -> Result<Vec<(PathBuf, PathBuf)>, WorkspaceError> {
        let mut found = Vec::new();
        let mut pending = vec![(self.root.clone(), PathBuf::new())];
        while let Some((dir, relative_dir)) = pending.pop() {
            let entries = std::fs::read_dir(&dir).map_err(|source| WorkspaceError::Walk {
                path: dir.clone(),
                source,
            })?;
            for entry in entries {
                let entry = entry.map_err(|source| WorkspaceError::Walk {
                    path: dir.clone(),
                    source,
                })?;
                let file_name = entry.file_name();
                let Some(name) = file_name.to_str() else {
                    // 文件名不是合法的 Unicode，当作认不出，跳过
                    continue;
                };
                if name.starts_with('.') {
                    continue;
                }
                let kind = entry.file_type().map_err(|source| WorkspaceError::Walk {
                    path: dir.clone(),
                    source,
                })?;
                let relative = relative_dir.join(name);
                if kind.is_dir() {
                    // 这个文件夹自己是一个工作空间：里面的文档只属于里面那个，外层不扫
                    if dir.join(name).join(META_DIR).is_dir() {
                        continue;
                    }
                    pending.push((dir.join(name), relative));
                } else if kind.is_file()
                    && Path::new(name)
                        .extension()
                        .is_some_and(|extension| extension == EXTENSION)
                {
                    found.push((dir.join(name), relative));
                }
            }
        }
        found.sort_by(|a, b| a.1.cmp(&b.1));
        Ok(found)
    }

    /// 打开工作空间里的一个包。path 是相对工作空间根的路径，只用来说明是哪个文件出了错。
    pub(super) fn load(&self, absolute: &Path, path: &str) -> Result<Package, WorkspaceError> {
        Package::open(absolute).map_err(|source| WorkspaceError::Package {
            path: path.to_string(),
            source,
        })
    }
}

/// 相对路径统一用斜杠写，和操作系统无关。
pub(super) fn relative_string(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

pub(super) fn file_facts(path: &Path) -> Result<FileFacts, WorkspaceError> {
    let unreadable = |source: std::io::Error| WorkspaceError::Walk {
        path: path.to_path_buf(),
        source,
    };
    let metadata = std::fs::metadata(path).map_err(unreadable)?;
    // 早于 1970 年的时间戳记成 0，不影响「变没变」的判断
    let mtime_ms = metadata
        .modified()
        .map_err(unreadable)?
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_millis() as i64)
        .unwrap_or(0);
    Ok(FileFacts {
        mtime_ms,
        size: metadata.len(),
    })
}
