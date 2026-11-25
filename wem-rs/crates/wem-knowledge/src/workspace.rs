//! 工作空间：一个文件夹，加上放在它里面的 `.wem` 目录。形状和 git 仓库一样。
//!
//! 文件夹里是事实：文档包一篇一个文件，别的文件随用户放。`.wem` 里是从这些文件算出来的
//! 东西，现在只有索引库。删掉 `.wem`，文件夹就不再是工作空间，文档一个不少。
//!
//! 它是文档唯一的写入口。改一篇文档只有一条路：打开包、在树上改、存盘、重建这一篇的索引。
//! 这几步拆到别处就保证不了一起成功，所以都收在这里。
//!
//! 扫描一遍，让索引和磁盘对齐：
//!
//! - 时间和大小都没变的文件不打开，直接跳过
//! - 索引里没有的文件：打开、算行、写进索引
//! - 换了路径、正文没变的文档：只改路径
//! - 变了的文件：正文哈希和索引里一样就只更新时间和大小，不一样就重建这一篇
//! - 同一篇文档出现在两个文件里：原来登记的那个还在，另一个就是副本，不进索引，
//!   两边的正文一样不一样都这样
//! - 索引里有、磁盘上没有的文档：删掉它的行
//! - 打不开的包跳过，别的文档照常扫，记进 broken 由调用方记日志；它在索引里原来的行不动
//! - 某个文件夹自己是一个工作空间（里面有 .wem）的，不往下扫，它的文档只属于它自己
//!
//! 路径按工作空间根的相对路径记，索引跟着文件夹走，整个工作空间搬走也不会断。
//! 只读索引的事不在这里，列文档、搜正文、查反链直接问索引。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::index::rows;
use crate::index::{DocEntry, DocRows, FileFacts, IndexError, IndexStore};
use crate::naming::{file_name, folder_of, folder_path};
use crate::ops::OpError;
use crate::wemd::{Asset, AssetId, DocTree, EXTENSION, Package, PackageError, new_id};
use wem_protocol::knowledge::{AssetsPutResult, BlockLookup, DocumentSnapshot};

/// 工作空间自己的目录，放在工作空间根下，和 git 的 `.git` 同一个位置。
pub const META_DIR: &str = ".wem";

/// 索引库在 `.wem` 里的文件名。
pub const INDEX_FILE: &str = "index.sqlite";

/// `.wem` 自带的忽略规则。有了它，整个目录不出现在 git 的状态里，Wem 不用去改用户的
/// `.gitignore`。想把某个文件留在版本库里，比如工作空间的设置，在这个文件里加一行例外。
const GITIGNORE: &str = "*\n";

// ─── 工作空间 ────────────────────────────────────────────────────────

/// 一个文件夹，和它 `.wem` 里的索引。
///
/// 工作空间自己不管并发：同一个工作空间同一时间只能有一个调用方在改，由持有它的人保证，
/// daemon 用一把锁。
pub struct Workspace {
    pub(crate) root: PathBuf,
    pub(crate) index: IndexStore,
}

/// 工作空间操作失败。
#[derive(Debug, thiserror::Error)]
pub enum WorkspaceError {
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
    #[error("工作空间里没有 {0} 这篇文档")]
    UnknownDoc(String),
    #[error("{doc_id} 这篇文档里没有 {asset_id} 这个资源")]
    UnknownAsset { doc_id: String, asset_id: String },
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
    #[error("打不开文件夹 {path}: {source}")]
    OpenRoot {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("{path} 不是一个文件夹")]
    NotAFolder { path: PathBuf },
    #[error("{path} 还没有初始化成工作空间")]
    NotInitialized { path: PathBuf },
    #[error("建不了 {path}: {source}")]
    CreateMeta {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("写不了 {path}: {source}")]
    WriteIgnore {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("打开 {path} 里的索引库失败: {source}")]
    OpenIndex {
        path: PathBuf,
        #[source]
        source: wem_db::DbInitError,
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

/// 文件夹的规范路径。Windows 上系统给的路径带着 \\?\ 前缀，给界面看、在接口里传都不合适。
fn canonical_root(root: &Path) -> Result<PathBuf, WorkspaceError> {
    let root = dunce::canonicalize(root).map_err(|source| WorkspaceError::OpenRoot {
        path: root.to_path_buf(),
        source,
    })?;
    if !root.is_dir() {
        return Err(WorkspaceError::NotAFolder { path: root });
    }
    Ok(root)
}

impl Workspace {
    /// 拿一个现成的索引拼一个工作空间。测试用，正式使用走 open。
    pub fn new(root: impl Into<PathBuf>, index: IndexStore) -> Self {
        Self {
            root: root.into(),
            index,
        }
    }

    /// 初始化一个工作空间：在文件夹里建 `.wem`、写它的忽略规则、建索引库。
    ///
    /// 已经初始化过的文件夹什么都不写，直接打开它，所以重复初始化是安全的。
    /// 这里不扫描，索引和磁盘的对齐由调用方扫一遍完成。
    pub fn init(root: &Path) -> Result<Self, WorkspaceError> {
        let root = canonical_root(root)?;
        let meta = root.join(META_DIR);
        std::fs::create_dir_all(&meta).map_err(|source| WorkspaceError::CreateMeta {
            path: meta.clone(),
            source,
        })?;
        let ignore = meta.join(".gitignore");
        if !ignore.exists() {
            std::fs::write(&ignore, GITIGNORE).map_err(|source| WorkspaceError::WriteIgnore {
                path: ignore,
                source,
            })?;
        }
        Self::open_meta(root, meta)
    }

    /// 打开一个已经初始化过的工作空间：`.wem` 必须在，打开它的索引库。
    ///
    /// 没初始化过就报 NotInitialized。要不要在那里初始化，由调用方决定；这里不建任何东西，
    /// 打开一个文件夹这个动作不往文件夹里写东西。
    pub fn open(root: &Path) -> Result<Self, WorkspaceError> {
        let root = canonical_root(root)?;
        let meta = root.join(META_DIR);
        if !meta.is_dir() {
            return Err(WorkspaceError::NotInitialized { path: root });
        }
        Self::open_meta(root, meta)
    }

    /// 打开 `.wem` 里的索引库，拼成工作空间。
    fn open_meta(root: PathBuf, meta: PathBuf) -> Result<Self, WorkspaceError> {
        let index_path = meta.join(INDEX_FILE);
        let index =
            IndexStore::open_file(&index_path).map_err(|source| WorkspaceError::OpenIndex {
                path: index_path,
                source,
            })?;
        Ok(Self { root, index })
    }

    /// 工作空间根的规范路径。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 工作空间的索引。只读的事从这里走：列文档、搜正文、查反链都只碰索引，不等改文档的人。
    pub fn index(&self) -> &IndexStore {
        &self.index
    }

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

    /// 打开工作空间里的一篇文档：按 ID 找到它的包，读出整棵树和这一版的版本号。
    pub fn open_document(&self, doc_id: &str) -> Result<DocumentSnapshot, WorkspaceError> {
        let known = self.locate(doc_id)?;
        let package = self.load(&self.root.join(&known.path), &known.path)?;
        self.opened(&package, &known.path)
    }

    /// 按块 ID 取块本身，连子块一起，从它所在的包里读。找不到的块，doc_id、doc_title
    /// 和 block 都是空的。只碰索引和读文件，不改任何东西。
    pub fn lookup(&self, block_ids: &[String]) -> Result<Vec<BlockLookup>, WorkspaceError> {
        let mut packages: BTreeMap<String, Package> = BTreeMap::new();
        let mut found = Vec::with_capacity(block_ids.len());
        for block_id in block_ids {
            let missing = || BlockLookup {
                block_id: block_id.clone(),
                doc_id: None,
                doc_title: None,
                block: None,
            };
            let Some(doc_id) = self.index.doc_of_block(block_id)? else {
                found.push(missing());
                continue;
            };
            let Some(known) = self.index.doc_by_id(&doc_id)? else {
                found.push(missing());
                continue;
            };
            if !packages.contains_key(&known.path) {
                packages.insert(
                    known.path.clone(),
                    self.load(&self.root.join(&known.path), &known.path)?,
                );
            }
            found.push(BlockLookup {
                block_id: block_id.clone(),
                doc_id: Some(doc_id),
                doc_title: Some(known.title),
                block: packages[&known.path].doc.get(block_id).cloned(),
            });
        }
        Ok(found)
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
    ) -> Result<DocumentSnapshot, WorkspaceError> {
        let (known, mut package) = self.open_checked(doc_id, expected_hash)?;
        let absolute = self.root.join(&known.path);
        change(&mut package.doc).map_err(|source| WorkspaceError::Op {
            path: known.path.clone(),
            source,
        })?;
        package
            .save(&absolute)
            .map_err(|source| WorkspaceError::Package {
                path: known.path.clone(),
                source,
            })?;
        self.reindex(&package, &known.path, &absolute)
    }

    /// 往一篇文档的包里放进一份资源，交回这一版的快照和资源的 ID。
    ///
    /// 资源不进索引行，正文也没动，所以存盘之后不重建索引，只把索引里记的文件时间和
    /// 大小对上，下一次扫描才不会把它当成变了的文件重新打开。
    pub fn put_asset(
        &self,
        doc_id: &str,
        expected_hash: Option<&str>,
        bytes: Vec<u8>,
        mime: Option<&str>,
    ) -> Result<AssetsPutResult, WorkspaceError> {
        let (known, mut package) = self.open_checked(doc_id, expected_hash)?;
        let absolute = self.root.join(&known.path);
        let asset_id = package.put_asset(bytes, mime);
        package
            .save(&absolute)
            .map_err(|source| WorkspaceError::Package {
                path: known.path.clone(),
                source,
            })?;
        self.index
            .relocate(doc_id, &known.path, file_facts(&absolute)?)?;
        Ok(AssetsPutResult {
            snapshot: self.opened(&package, &known.path)?,
            asset_id: asset_id.hex(),
        })
    }

    /// 按 ID 读出一篇文档里的一份资源。
    pub fn asset(&self, doc_id: &str, asset_id: &str) -> Result<Asset, WorkspaceError> {
        let known = self.locate(doc_id)?;
        let not_found = || WorkspaceError::UnknownAsset {
            doc_id: doc_id.to_string(),
            asset_id: asset_id.to_string(),
        };
        let Some(id) = AssetId::from_hex(asset_id) else {
            return Err(not_found());
        };
        let mut package = self.load(&self.root.join(&known.path), &known.path)?;
        package.assets.remove(&id).ok_or_else(not_found)
    }

    /// 新建一篇空文档，ID 由这里生成。folder 是相对工作空间根的文件夹，空串就是根。
    pub fn create(&self, folder: &str, title: &str) -> Result<DocumentSnapshot, WorkspaceError> {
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
    ) -> Result<DocumentSnapshot, WorkspaceError> {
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
    ) -> Result<DocumentSnapshot, WorkspaceError> {
        let (known, package) = self.open_checked(doc_id, expected_hash)?;
        let folder = folder_path(folder)?;
        if folder_of(&known.path) == folder {
            return self.opened(&package, &known.path);
        }
        self.write(&package, &folder, Some(&known.path))
    }

    /// 删掉一篇文档：文件和它的索引行。
    pub fn delete(&self, doc_id: &str, expected_hash: Option<&str>) -> Result<(), WorkspaceError> {
        let (known, _) = self.open_checked(doc_id, expected_hash)?;
        let absolute = self.root.join(&known.path);
        std::fs::remove_file(&absolute).map_err(|source| WorkspaceError::Walk {
            path: absolute,
            source,
        })?;
        self.index.remove(doc_id)?;
        Ok(())
    }

    /// 把一个包算成索引行。树不合法时这里就会报错。
    fn rows(&self, package: &Package, path: &str) -> Result<DocRows, WorkspaceError> {
        rows::of(package).map_err(|source| WorkspaceError::Package {
            path: path.to_string(),
            source: PackageError::Body(source),
        })
    }

    /// 存盘之后重建这一篇的索引，交回这一版的快照。文件的时间按存盘之后的算。
    fn reindex(
        &self,
        package: &Package,
        path: &str,
        absolute: &Path,
    ) -> Result<DocumentSnapshot, WorkspaceError> {
        let rows = self.rows(package, path)?;
        self.index.replace(&rows, path, file_facts(absolute)?)?;
        Ok(DocumentSnapshot {
            version: rows.content_hash,
            document: package.doc.clone(),
        })
    }

    /// 一篇文档在索引里登记的位置。
    fn locate(&self, doc_id: &str) -> Result<DocEntry, WorkspaceError> {
        self.index
            .doc_by_id(doc_id)?
            .ok_or_else(|| WorkspaceError::UnknownDoc(doc_id.to_string()))
    }

    /// 打开一篇文档，并按调用方给的版本核对。版本对不上就不打开。
    fn open_checked(
        &self,
        doc_id: &str,
        expected_hash: Option<&str>,
    ) -> Result<(DocEntry, Package), WorkspaceError> {
        let known = self.locate(doc_id)?;
        let package = self.load(&self.root.join(&known.path), &known.path)?;
        if let Some(expected) = expected_hash
            && self.version_of(&package, &known.path)? != expected
        {
            return Err(WorkspaceError::Stale {
                doc_id: doc_id.to_string(),
            });
        }
        Ok((known, package))
    }

    /// 交给调用方的：树，和这一版的版本号。
    fn opened(&self, package: &Package, path: &str) -> Result<DocumentSnapshot, WorkspaceError> {
        Ok(DocumentSnapshot {
            version: self.version_of(package, path)?,
            document: package.doc.clone(),
        })
    }

    /// 这一版正文的哈希。只用哈希的时候不把整篇的索引行都算出来。
    fn version_of(&self, package: &Package, path: &str) -> Result<String, WorkspaceError> {
        rows::content_hash(&package.doc).map_err(|source| WorkspaceError::Package {
            path: path.to_string(),
            source: PackageError::Body(source),
        })
    }

    /// 把一个包写进一个文件夹，文件名按标题定，再记进索引。previous 是它原来所在的
    /// 路径：写了新文件之后把旧文件删掉。文件名没变的时候就是原地覆盖。
    fn write(
        &self,
        package: &Package,
        folder: &Path,
        previous: Option<&str>,
    ) -> Result<DocumentSnapshot, WorkspaceError> {
        let directory = self.root.join(folder);
        std::fs::create_dir_all(&directory).map_err(|source| WorkspaceError::Walk {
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
            .map_err(|source| WorkspaceError::Package {
                path: path.clone(),
                source,
            })?;
        let snapshot = self.reindex(package, &path, &absolute)?;
        if let Some(previous) = previous
            && previous != path
        {
            self.drop_previous(previous, &absolute);
        }
        Ok(snapshot)
    }

    /// 改名或换文件夹之后，旧路径上的文件不要了。
    ///
    /// 只差大小写的两个路径在 Windows 和 macOS 默认的文件系统上是同一个文件，存盘已经把它
    /// 覆盖了：这时删旧路径就是把刚存的删掉，所以改成把磁盘上的名字换成新的写法。
    /// 两个路径都 canonicalize 之后比较，拿不到就按不同的文件处理。
    fn drop_previous(&self, previous: &str, current: &Path) {
        let old = self.root.join(previous);
        let same_file = std::fs::canonicalize(&old)
            .ok()
            .zip(std::fs::canonicalize(current).ok())
            .is_some_and(|(a, b)| a == b);
        let dropped = if same_file {
            std::fs::rename(&old, current)
        } else {
            std::fs::remove_file(&old)
        };
        if let Err(source) = dropped {
            // 旧文件删不掉不算失败：新文件已经写好，索引也指向它。留下的旧文件下一次扫描
            // 会作为副本报出来，不会被采用
            tracing::warn!(path = previous, %source, "改名之后旧文件没有删掉");
        }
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
    fn load(&self, absolute: &Path, path: &str) -> Result<Package, WorkspaceError> {
        Package::open(absolute).map_err(|source| WorkspaceError::Package {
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

fn file_facts(path: &Path) -> Result<FileFacts, WorkspaceError> {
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
