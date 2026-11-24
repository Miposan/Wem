//! 空间：一个装着文档包的文件夹，和它的索引。文件夹是事实，索引跟着它走。
//!
//! 它是文档唯一的写入口。改一篇文档只有一条路：打开包、在树上改、存盘、重建这一篇的索引。
//! 这几步拆到别处就保证不了一起成功，所以都收在这里。
//!
//! 扫描一遍，让索引和磁盘对齐：
//!
//! - 时间和大小都没变的文件不打开，直接跳过
//! - 索引里没有的文件：打开、算行、写进索引
//! - 换了路径、正文没变的文档：只改路径。原来登记的文件还在，新文件就是副本，不进索引
//! - 变了的文件：正文哈希和索引里一样就只更新时间和大小，不一样就重建这一篇
//! - 索引里有、磁盘上没有的文档：删掉它的行
//!
//! 路径按空间根的相对路径记，整个空间搬走也不会断。
//! 只读索引的事不在这里，列文档和搜正文直接问索引。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::index::rows;
use crate::index::{DocEntry, DocRows, FileFacts, IndexError, IndexStore};
use crate::naming::{file_name, folder_of, folder_path};
use crate::ops::OpError;
use crate::wemd::{DocTree, EXTENSION, Package, PackageError, new_id};
use wem_protocol::knowledge::DocumentSnapshot;

/// 空间根下不扫的三个目录，它们各有自己的管理方式。
pub(crate) const RESERVED: [&str; 3] = ["assets", "widgets", "plugins"];

// ─── 空间 ────────────────────────────────────────────────────────

/// 一个装着文档包的文件夹，和它的索引。
///
/// 空间自己不管并发：同一个空间同一时间只能有一个调用方在改，由持有它的人保证，
/// daemon 用一把锁。
pub struct Space {
    pub(crate) root: PathBuf,
    pub(crate) index: IndexStore,
}

/// 空间操作失败。
#[derive(Debug, thiserror::Error)]
pub enum SpaceError {
    #[error("读不了 {path}: {source}")]
    Walk {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("打开 {path} 失败: {source}")]
    Package {
        path: String,
        #[source]
        source: PackageError,
    },
    #[error("空间里没有 {0} 这篇文档")]
    UnknownDoc(String),
    #[error("文件夹 {folder} 不能用：{reason}")]
    BadFolder {
        folder: String,
        reason: &'static str,
    },
    #[error("改 {path} 失败: {source}")]
    Op {
        path: String,
        #[source]
        source: OpError,
    },
    #[error("{doc_id} 在你读过之后被别人改过了，重读之后再改")]
    Stale { doc_id: String },
    #[error(transparent)]
    Index(#[from] IndexError),
}

/// 一次扫描的结果。调用方拿它记日志，测试拿它核对每一步走了哪条路。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scan {
    /// 新建或重建了索引的文档。
    pub indexed: Vec<String>,
    /// 换了路径、正文没变的文档。
    pub relocated: Vec<String>,
    /// 时间或大小变了、正文没变的文档。
    pub touched: Vec<String>,
    /// 从空间里消失的文档。
    pub removed: Vec<String>,
    /// 同一篇文档出现在两个文件里。记下没被采用的那个文件的路径，它不进索引。
    pub duplicates: Vec<String>,
    /// 什么都没变、没有被打开的文件数。
    pub unchanged: usize,
}

impl Space {
    pub fn new(root: impl Into<PathBuf>, index: IndexStore) -> Self {
        Self {
            root: root.into(),
            index,
        }
    }

    /// 扫描整个空间，让索引和磁盘对齐。
    ///
    /// 每次都过一遍文件名、时间和大小。没变的文件不会被打开，
    /// 所以代价和文件数成正比，和内容的大小无关。
    pub fn scan(&self) -> Result<Scan, SpaceError> {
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
            let package = self.load(&absolute, &path)?;
            let doc_id = package.doc.id.clone();
            let rows = rows::of(&package).map_err(|source| SpaceError::Package {
                path: path.clone(),
                source: PackageError::Body(source),
            })?;
            let same_text = |known: &crate::index::DocEntry| known.entry_hash == rows.content_hash;
            if at_path
                .as_ref()
                .is_some_and(|known| known.doc_id == doc_id && same_text(known))
            {
                // 还在原来的路径上，只是被重新存了一次，内容没变
                self.index.relocate(&doc_id, &path, facts)?;
                scan.touched.push(doc_id.clone());
            } else if let Some(known) = self
                .index
                .doc_by_id(&doc_id)?
                .filter(|known| known.path != path && same_text(known))
            {
                if self.root.join(&known.path).exists() {
                    // 同一篇文档在两个文件里。认登记在案的那个还在的，这一个当副本：
                    // 两边都认的话，每扫一遍，索引都会在两个路径之间来回改
                    scan.duplicates.push(path.clone());
                    seen.insert(doc_id);
                    continue;
                }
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

    /// 打开一篇文档。
    pub fn open(&self, doc_id: &str) -> Result<DocumentSnapshot, SpaceError> {
        let known = self.locate(doc_id)?;
        let package = self.load(&self.root.join(&known.path), &known.path)?;
        self.opened(&package, &known.path)
    }

    /// 改一篇文档：打开它的包，在树上做改动，存盘，再重建这一篇的索引。
    /// 交回改完的树，和新的版本号。
    ///
    /// 改动不合规，或者存盘失败，磁盘上的文件不变。存盘成功但索引没写进去时，文件
    /// 已经是新的，下一次扫描会把索引补齐。
    ///
    /// expected_hash 是调用方读到的哪一版的正文哈希。给了它，而文档此后被别人改过，
    /// 这次修改就拒绝，调用方重读之后再来。不给就是不检查，按锚点生效。
    pub fn edit(
        &self,
        doc_id: &str,
        expected_hash: Option<&str>,
        change: impl FnOnce(&mut DocTree) -> Result<(), OpError>,
    ) -> Result<DocumentSnapshot, SpaceError> {
        let (known, mut package) = self.open_checked(doc_id, expected_hash)?;
        let absolute = self.root.join(&known.path);
        change(&mut package.doc).map_err(|source| SpaceError::Op {
            path: known.path.clone(),
            source,
        })?;
        package
            .save(&absolute)
            .map_err(|source| SpaceError::Package {
                path: known.path.clone(),
                source,
            })?;
        self.reindex(&package, &known.path, &absolute)?;
        self.opened(&package, &known.path)
    }

    /// 新建一篇空文档，ID 由这里生成。folder 是相对空间根的文件夹，空串就是根。
    pub fn create(&self, folder: &str, title: &str) -> Result<DocumentSnapshot, SpaceError> {
        let folder = folder_path(folder)?;
        let package = Package::new(DocTree::new(new_id(), title));
        self.write(&package, &folder, None)
    }

    /// 改标题。文件名跟着标题走，所以文件可能被改名。
    pub fn rename(
        &self,
        doc_id: &str,
        expected_hash: Option<&str>,
        title: &str,
    ) -> Result<DocumentSnapshot, SpaceError> {
        let (known, mut package) = self.open_checked(doc_id, expected_hash)?;
        if package.doc.title == title {
            return self.opened(&package, &known.path);
        }
        package.doc.title = title.to_string();
        let folder = folder_of(&known.path);
        self.write(&package, &folder, Some(&known.path))
    }

    /// 把文档挪进另一个文件夹。
    pub fn move_to(
        &self,
        doc_id: &str,
        expected_hash: Option<&str>,
        folder: &str,
    ) -> Result<DocumentSnapshot, SpaceError> {
        let (known, package) = self.open_checked(doc_id, expected_hash)?;
        let folder = folder_path(folder)?;
        if folder_of(&known.path) == folder {
            return self.opened(&package, &known.path);
        }
        self.write(&package, &folder, Some(&known.path))
    }

    /// 删掉一篇文档：文件和它的索引行。
    pub fn delete(&self, doc_id: &str, expected_hash: Option<&str>) -> Result<(), SpaceError> {
        let (known, _) = self.open_checked(doc_id, expected_hash)?;
        let absolute = self.root.join(&known.path);
        std::fs::remove_file(&absolute).map_err(|source| SpaceError::Walk {
            path: absolute,
            source,
        })?;
        self.index.remove(doc_id)?;
        Ok(())
    }

    /// 把一个包算成索引行。树不合法时这里就会报错。
    fn rows(&self, package: &Package, path: &str) -> Result<DocRows, SpaceError> {
        rows::of(package).map_err(|source| SpaceError::Package {
            path: path.to_string(),
            source: PackageError::Body(source),
        })
    }

    /// 存盘之后重建这一篇的索引。文件的时间按存盘之后的算。
    fn reindex(&self, package: &Package, path: &str, absolute: &Path) -> Result<(), SpaceError> {
        let rows = self.rows(package, path)?;
        self.index.replace(&rows, path, file_facts(absolute)?)?;
        Ok(())
    }

    /// 一篇文档在索引里登记的位置。
    fn locate(&self, doc_id: &str) -> Result<DocEntry, SpaceError> {
        self.index
            .doc_by_id(doc_id)?
            .ok_or_else(|| SpaceError::UnknownDoc(doc_id.to_string()))
    }

    /// 打开一篇文档，并按调用方给的版本核对。版本对不上就不打开。
    fn open_checked(
        &self,
        doc_id: &str,
        expected_hash: Option<&str>,
    ) -> Result<(DocEntry, Package), SpaceError> {
        let known = self.locate(doc_id)?;
        let package = self.load(&self.root.join(&known.path), &known.path)?;
        if let Some(expected) = expected_hash
            && self.rows(&package, &known.path)?.content_hash != expected
        {
            return Err(SpaceError::Stale {
                doc_id: doc_id.to_string(),
            });
        }
        Ok((known, package))
    }

    /// 交给调用方的：树，和这一版的版本号。
    fn opened(&self, package: &Package, path: &str) -> Result<DocumentSnapshot, SpaceError> {
        Ok(DocumentSnapshot {
            version: self.rows(package, path)?.content_hash,
            document: package.doc.clone(),
        })
    }

    /// 把一个包写进一个文件夹，文件名按标题定，再记进索引。previous 是它原来所在的
    /// 路径：写了新文件之后把旧文件删掉。文件名没变的时候就是原地覆盖。
    fn write(
        &self,
        package: &Package,
        folder: &Path,
        previous: Option<&str>,
    ) -> Result<DocumentSnapshot, SpaceError> {
        let directory = self.root.join(folder);
        std::fs::create_dir_all(&directory).map_err(|source| SpaceError::Walk {
            path: directory,
            source,
        })?;
        let name = file_name(
            &self.root,
            folder,
            &package.doc.title,
            &package.doc.id,
            &mut BTreeSet::new(),
        );
        let path = relative_string(&folder.join(name));
        let absolute = self.root.join(&path);
        package
            .save(&absolute)
            .map_err(|source| SpaceError::Package {
                path: path.clone(),
                source,
            })?;
        self.reindex(package, &path, &absolute)?;
        if let Some(previous) = previous
            && previous != path
        {
            // 旧文件删不掉不算失败：新文件已经写好，旧的那份下一次扫描会作为副本报出来
            if let Err(source) = std::fs::remove_file(self.root.join(previous)) {
                tracing::warn!(path = previous, %source, "改名之后旧文件没有删掉");
            }
        }
        self.opened(package, &path)
    }

    /// 空间里的全部文档包：绝对路径，和相对空间根的路径。按相对路径排。
    fn packages(&self) -> Result<Vec<(PathBuf, PathBuf)>, SpaceError> {
        let mut found = Vec::new();
        let mut pending = vec![(self.root.clone(), PathBuf::new())];
        while let Some((dir, relative_dir)) = pending.pop() {
            let entries = std::fs::read_dir(&dir).map_err(|source| SpaceError::Walk {
                path: dir.clone(),
                source,
            })?;
            for entry in entries {
                let entry = entry.map_err(|source| SpaceError::Walk {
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
                let kind = entry.file_type().map_err(|source| SpaceError::Walk {
                    path: dir.clone(),
                    source,
                })?;
                let relative = relative_dir.join(name);
                if kind.is_dir() {
                    // 三个保留目录只在空间根上不扫，更深的同名目录是用户自己的文件夹
                    if relative_dir.as_os_str().is_empty() && RESERVED.contains(&name) {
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

    /// 打开空间里的一个包。path 是相对空间根的路径，只用来说明是哪个文件出了错。
    fn load(&self, absolute: &Path, path: &str) -> Result<Package, SpaceError> {
        Package::open(absolute).map_err(|source| SpaceError::Package {
            path: path.to_string(),
            source,
        })
    }
}

/// 相对路径统一用斜杠写，和操作系统无关。
fn relative_string(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn file_facts(path: &Path) -> Result<FileFacts, SpaceError> {
    let unreadable = |source: std::io::Error| SpaceError::Walk {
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
