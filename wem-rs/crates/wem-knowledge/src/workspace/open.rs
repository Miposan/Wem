//! 工作空间怎么来：在一个文件夹里初始化，或者打开一个已经初始化过的。

use std::path::{Path, PathBuf};

use crate::index::IndexStore;

use super::WorkspaceError;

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
    pub(super) root: PathBuf,
    pub(super) index: IndexStore,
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
}
