//! 空间：一个装着文档包的文件夹。文件夹是事实，索引跟着它走。
//!
//! 扫描一遍，让索引和磁盘对齐：
//!
//! - 时间和大小都没变的文件不打开，直接跳过
//! - 索引里没有的文件：打开、算行、写进索引。如果它的文档 ID 之前登记在别的路径上、
//!   正文也没变，那就是改名或移动，只改路径
//! - 变了的文件：正文哈希和索引里一样就只更新时间和大小，不一样就重建这一篇
//! - 索引里有、磁盘上没有的文档：删掉它的行
//!
//! 路径按空间根的相对路径记，整个空间搬走也不会断。
//! 空间根下的 assets、widgets、plugins 三个目录不扫，它们各有自己的管理方式。
//! 以点开头的文件和目录不扫，存盘时的临时文件就在其中。

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::index::{DocInfo, FileFacts, IndexError, IndexStore, IndexedDoc, SearchHit, index};
use crate::ops::OpError;
use crate::package::{DocTree, EXTENSION, Package, PackageError, new_id};

// ─── 空间 ────────────────────────────────────────────────────────

/// 空间根下不扫的三个目录。
const RESERVED: [&str; 3] = ["assets", "widgets", "plugins"];

/// 一个装着文档包的文件夹，和它的索引。
///
/// 它是文档的唯一写入口。空间自己不管并发：同一个空间同一时间只能有一个调用方在改，
/// 由持有它的人保证，daemon 用一把锁。
pub struct Space {
    root: PathBuf,
    index: IndexStore,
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

/// 打开一篇文档拿到的内容。
#[derive(Debug, Clone, PartialEq)]
pub struct Opened {
    pub tree: DocTree,
    /// 这一版的版本号。改这篇文档的时候带上它，文档此后被别人改过就会被拒绝。
    pub version: String,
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
            let rows = index(&package).map_err(|source| SpaceError::Package {
                path: path.clone(),
                source: PackageError::Doc(source),
            })?;
            let same_text = |known: &crate::index::DocInfo| known.entry_hash == rows.content_hash;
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

    /// 空间里的全部文档，按所在的路径排。
    pub fn list(&self) -> Result<Vec<DocInfo>, SpaceError> {
        Ok(self.index.docs()?)
    }

    /// 打开一篇文档。
    pub fn open(&self, doc_id: &str) -> Result<Opened, SpaceError> {
        let known = self.locate(doc_id)?;
        let package = self.load(&self.root.join(&known.path), &known.path)?;
        self.opened(&package, &known.path)
    }

    /// 搜正文。doc 给了就只搜那一篇。limit 是最多回几条。
    pub fn search(
        &self,
        query: &str,
        doc: Option<&str>,
        limit: usize,
    ) -> Result<Vec<SearchHit>, SpaceError> {
        Ok(self.index.search(query, doc, limit)?)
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
    ) -> Result<Opened, SpaceError> {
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
    pub fn create(&self, folder: &str, title: &str) -> Result<Opened, SpaceError> {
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
    ) -> Result<Opened, SpaceError> {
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
    ) -> Result<Opened, SpaceError> {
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
    fn rows(&self, package: &Package, path: &str) -> Result<IndexedDoc, SpaceError> {
        index(package).map_err(|source| SpaceError::Package {
            path: path.to_string(),
            source: PackageError::Doc(source),
        })
    }

    /// 存盘之后重建这一篇的索引。文件的时间按存盘之后的算。
    fn reindex(&self, package: &Package, path: &str, absolute: &Path) -> Result<(), SpaceError> {
        let rows = self.rows(package, path)?;
        self.index.replace(&rows, path, file_facts(absolute)?)?;
        Ok(())
    }

    /// 一篇文档在索引里登记的位置。
    fn locate(&self, doc_id: &str) -> Result<DocInfo, SpaceError> {
        self.index
            .doc_by_id(doc_id)?
            .ok_or_else(|| SpaceError::UnknownDoc(doc_id.to_string()))
    }

    /// 打开一篇文档，并按调用方给的版本核对。版本对不上就不打开。
    fn open_checked(
        &self,
        doc_id: &str,
        expected_hash: Option<&str>,
    ) -> Result<(DocInfo, Package), SpaceError> {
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
    fn opened(&self, package: &Package, path: &str) -> Result<Opened, SpaceError> {
        Ok(Opened {
            version: self.rows(package, path)?.content_hash,
            tree: package.doc.clone(),
        })
    }

    /// 把一个包写进一个文件夹，文件名按标题定，再记进索引。previous 是它原来所在的
    /// 路径：写了新文件之后把旧文件删掉。文件名没变的时候就是原地覆盖。
    fn write(
        &self,
        package: &Package,
        folder: &Path,
        previous: Option<&str>,
    ) -> Result<Opened, SpaceError> {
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

/// 标题里能当文件名用的那部分。文件名不许用的字符换成下划线，首尾的点和空格去掉，
/// 空标题叫「未命名」。
pub fn file_stem(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|character| {
            let forbidden = matches!(
                character,
                '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'
            );
            if forbidden || character.is_control() {
                '_'
            } else {
                character
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(|character| character == '.' || character == ' ');
    // 整个标题都是不能用的字符时，替换完只剩一串下划线，和没有标题是一回事
    if trimmed.is_empty() || trimmed.chars().all(|character| character == '_') {
        "未命名".to_string()
    } else {
        trimmed.to_string()
    }
}

/// 给一篇文档定文件名。
///
/// 同名的文件如果是同一篇文档（ID 相同），就沿用这个名字，存盘时覆盖它，所以重复导入
/// 不会多出副本。同名但是别的文档，或者根本不是文档包，就不碰它，加序号往后排。
/// taken 是这个文件夹里这一轮已经发出去的名字。
pub fn file_name(
    root: &Path,
    folder: &Path,
    title: &str,
    doc_id: &str,
    taken: &mut BTreeSet<String>,
) -> String {
    let stem = file_stem(title);
    let mut name = format!("{stem}.{EXTENSION}");
    let mut serial = 2;
    loop {
        if !taken.contains(&name) {
            let absolute = root.join(folder).join(&name);
            let same_document =
                Package::open(&absolute).is_ok_and(|package| package.doc.id == doc_id);
            if !absolute.exists() || same_document {
                break;
            }
        }
        name = format!("{stem} ({serial}).{EXTENSION}");
        serial += 1;
    }
    taken.insert(name.clone());
    name
}

/// 调用方给的文件夹，换成相对空间根的路径。
///
/// 只接受空间里的相对路径：不能往上走，不能是绝对路径，也不能落在三个保留目录里。
/// 以点开头的目录扫描时不扫，放进去的文档没有人看得见，所以也不收。
fn folder_path(folder: &str) -> Result<PathBuf, SpaceError> {
    let bad = |reason| SpaceError::BadFolder {
        folder: folder.to_string(),
        reason,
    };
    let mut path = PathBuf::new();
    for component in Path::new(folder).components() {
        match component {
            Component::Normal(name) => {
                let Some(name) = name.to_str() else {
                    return Err(bad("不是合法的文字"));
                };
                if path.as_os_str().is_empty() && RESERVED.contains(&name) {
                    return Err(bad("是空间的保留目录"));
                }
                if name.starts_with('.') {
                    return Err(bad("以点开头的目录不扫"));
                }
                path.push(name);
            }
            Component::CurDir => {}
            Component::ParentDir => return Err(bad("不能往上走")),
            Component::RootDir | Component::Prefix(_) => {
                return Err(bad("必须是空间里的相对路径"));
            }
        }
    }
    Ok(path)
}

/// 一篇文档所在的文件夹，相对空间根。根上的文档得到空路径。
fn folder_of(path: &str) -> PathBuf {
    Path::new(path)
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new(""))
        .to_path_buf()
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::{insert, update};
    use crate::package::{BlockNode, parse};
    use wem_protocol::knowledge::{BlockChange, Position};

    /// 一篇只有一个段落的文档。body 的长度会变，文件大小跟着变。
    fn package(id: &str, title: &str, body: &str) -> Package {
        let text = format!(
            "{{\"id\":\"{id}\",\"type\":\"doc\",\"title\":\"{title}\",\"children\":[\n  {{\"id\":\"{id}-p\",\"type\":\"paragraph\",\"content\":\"{body}\"}}\n]}}\n"
        );
        Package::new(parse(&text).unwrap())
    }

    fn space(root: &Path) -> Space {
        Space::new(root, IndexStore::open(wem_db::open_memory_db()).unwrap())
    }

    fn save(root: &Path, relative: &str, package: &Package) {
        let path = root.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        package.save(&path).unwrap();
    }

    fn paths(space: &Space) -> Vec<String> {
        let mut found: Vec<String> = space
            .index
            .docs()
            .unwrap()
            .into_iter()
            .map(|doc| doc.path)
            .collect();
        found.sort();
        found
    }

    #[test]
    fn new_files_are_indexed_and_gone_files_are_dropped() {
        let root = tempfile::tempdir().unwrap();
        save(root.path(), "甲.wemd", &package("d-a", "甲", "第一篇"));
        save(root.path(), "笔记/乙.wemd", &package("d-b", "乙", "第二篇"));

        let space = space(root.path());
        let mut indexed = space.scan().unwrap().indexed;
        indexed.sort();
        assert_eq!(indexed, vec!["d-a", "d-b"]);
        assert_eq!(paths(&space), vec!["甲.wemd", "笔记/乙.wemd"]);
        let titles: Vec<String> = space
            .index
            .docs()
            .unwrap()
            .into_iter()
            .map(|doc| doc.title)
            .collect();
        assert_eq!(titles.len(), 2);

        std::fs::remove_file(root.path().join("甲.wemd")).unwrap();
        let again = space.scan().unwrap();
        assert_eq!(again.removed, vec!["d-a"]);
        assert_eq!(again.unchanged, 1);
        assert_eq!(paths(&space), vec!["笔记/乙.wemd"]);
        assert_eq!(space.index.doc_of_block("d-a-p").unwrap(), None);
    }

    #[test]
    fn unchanged_files_are_not_opened() {
        let root = tempfile::tempdir().unwrap();
        save(root.path(), "甲.wemd", &package("d-a", "甲", "第一篇"));
        save(root.path(), "乙.wemd", &package("d-b", "乙", "第二篇"));
        let space = space(root.path());
        space.scan().unwrap();
        let again = space.scan().unwrap();
        assert_eq!(
            again,
            Scan {
                unchanged: 2,
                ..Scan::default()
            }
        );
    }

    #[test]
    fn a_changed_file_is_reindexed() {
        let root = tempfile::tempdir().unwrap();
        save(root.path(), "甲.wemd", &package("d-a", "甲", "短"));
        let space = space(root.path());
        space.scan().unwrap();
        assert!(
            space
                .index
                .search("长了很多的那一段", None, 50)
                .unwrap()
                .is_empty()
        );

        save(
            root.path(),
            "甲.wemd",
            &package("d-a", "甲", "长了很多的那一段"),
        );
        let again = space.scan().unwrap();
        assert_eq!(again.indexed, vec!["d-a"]);
        let hits = space.index.search("长了很多的那一段", None, 50).unwrap();
        assert_eq!(hits.len(), 1);
    }

    #[test]
    fn a_renamed_file_is_relocated_not_reindexed() {
        let root = tempfile::tempdir().unwrap();
        save(root.path(), "甲.wemd", &package("d-a", "甲", "第一篇"));
        let space = space(root.path());
        space.scan().unwrap();

        std::fs::create_dir_all(root.path().join("归档")).unwrap();
        std::fs::rename(
            root.path().join("甲.wemd"),
            root.path().join("归档/丙.wemd"),
        )
        .unwrap();
        let again = space.scan().unwrap();
        assert_eq!(again.relocated, vec!["d-a"]);
        assert!(again.indexed.is_empty(), "改名不该重建索引");
        assert_eq!(space.index.doc_by_path("甲.wemd").unwrap(), None);
        assert_eq!(
            space
                .index
                .doc_by_path("归档/丙.wemd")
                .unwrap()
                .unwrap()
                .title,
            "甲"
        );
    }

    #[test]
    fn reserved_folders_and_dot_files_are_skipped() {
        let root = tempfile::tempdir().unwrap();
        save(root.path(), "甲.wemd", &package("d-a", "甲", "第一篇"));
        save(
            root.path(),
            "assets/乙.wemd",
            &package("d-b", "乙", "不该被扫到"),
        );
        save(
            root.path(),
            ".甲.wemd.tmp",
            &package("d-c", "丙", "临时文件"),
        );
        save(
            root.path(),
            "笔记/.丁.wemd",
            &package("d-d", "丁", "隐藏文件"),
        );
        save(
            root.path(),
            "笔记/assets/戊.wemd",
            &package("d-e", "戊", "更深处的同名目录是用户自己的"),
        );
        std::fs::write(root.path().join("说明.txt"), "不是文档包").unwrap();

        let space = space(root.path());
        space.scan().unwrap();
        assert_eq!(paths(&space), vec!["甲.wemd", "笔记/assets/戊.wemd"]);
    }

    #[test]
    fn a_broken_file_names_itself() {
        let root = tempfile::tempdir().unwrap();
        save(root.path(), "甲.wemd", &package("d-a", "甲", "第一篇"));
        std::fs::write(root.path().join("坏.wemd"), "这不是一个包").unwrap();
        let space = space(root.path());
        let error = space.scan().unwrap_err().to_string();
        assert!(error.contains("坏.wemd"), "应说明是哪个文件打不开: {error}");
    }

    fn paragraph(id: &str, content: &str) -> BlockNode {
        BlockNode {
            id: id.to_string(),
            block_type: "paragraph".to_string(),
            content: Some(content.to_string()),
            reference: None,
            props: serde_json::Map::new(),
            children: Vec::new(),
        }
    }

    /// 磁盘上这一篇现在的正文哈希，也就是一个读者读到的那一版
    fn hash_on_disk(root: &Path, relative: &str) -> String {
        crate::index::index(&Package::open(&root.join(relative)).unwrap())
            .unwrap()
            .content_hash
    }

    #[test]
    fn editing_goes_through_the_file_and_the_index() {
        let root = tempfile::tempdir().unwrap();
        save(root.path(), "甲.wemd", &package("d-a", "甲", "原来的一段"));
        let space = space(root.path());
        space.scan().unwrap();

        let edited = space
            .edit("d-a", None, |tree| {
                update(
                    tree,
                    "d-a-p",
                    BlockChange {
                        content: Some(Some("改过的一段".into())),
                        ..BlockChange::default()
                    },
                )
            })
            .unwrap();
        assert_eq!(
            edited.tree.get("d-a-p").unwrap().content.as_deref(),
            Some("改过的一段")
        );

        // 再打开一次，拿到的就是刚改完的这一版
        assert_eq!(space.open("d-a").unwrap(), edited);
        // 索引跟着变了
        assert!(
            space
                .index
                .search("原来的一段", None, 50)
                .unwrap()
                .is_empty()
        );
        assert_eq!(space.index.search("改过的一段", None, 50).unwrap().len(), 1);
        // 再扫一遍，什么都不用做
        assert_eq!(space.scan().unwrap().unchanged, 1);
    }

    #[test]
    fn a_refused_change_leaves_the_file_and_the_index_alone() {
        let root = tempfile::tempdir().unwrap();
        save(root.path(), "甲.wemd", &package("d-a", "甲", "原来的一段"));
        let space = space(root.path());
        space.scan().unwrap();

        let error = space
            .edit("d-a", None, |tree| {
                update(tree, "没有这个块", BlockChange::default())
            })
            .unwrap_err();
        assert!(matches!(error, SpaceError::Op { .. }), "{error}");
        assert!(matches!(
            space.edit("没有这篇", None, |_| Ok(())).unwrap_err(),
            SpaceError::UnknownDoc(_)
        ));

        assert_eq!(
            Package::open(&root.path().join("甲.wemd")).unwrap(),
            package("d-a", "甲", "原来的一段")
        );
        assert_eq!(space.index.search("原来的一段", None, 50).unwrap().len(), 1);
        assert_eq!(space.scan().unwrap().unchanged, 1);
    }

    #[test]
    fn a_change_must_be_based_on_what_the_writer_read() {
        let root = tempfile::tempdir().unwrap();
        save(root.path(), "甲.wemd", &package("d-a", "甲", "第一版"));
        let space = space(root.path());
        space.scan().unwrap();
        let read = hash_on_disk(root.path(), "甲.wemd");

        // 带着读到的版本，改得动
        space
            .edit("d-a", Some(&read), |tree| {
                insert(tree, Position::default(), paragraph("n1", "新的一段"))
            })
            .unwrap();
        assert_ne!(hash_on_disk(root.path(), "甲.wemd"), read);

        // 还拿旧版本来的，拒绝，文件不动
        let error = space
            .edit("d-a", Some(&read), |tree| {
                insert(tree, Position::default(), paragraph("n2", "又一段"))
            })
            .unwrap_err();
        assert!(matches!(error, SpaceError::Stale { .. }), "{error}");
        let on_disk = Package::open(&root.path().join("甲.wemd")).unwrap();
        assert!(on_disk.doc.get("n1").is_some());
        assert!(on_disk.doc.get("n2").is_none());
    }

    #[test]
    fn file_names_come_from_titles() {
        assert_eq!(file_stem("整理登录模块"), "整理登录模块");
        assert_eq!(file_stem("a/b:c"), "a_b_c");
        assert_eq!(file_stem("  名字.  "), "名字");
        assert_eq!(file_stem(""), "未命名");
        assert_eq!(file_stem("///"), "未命名");
    }

    #[test]
    fn a_new_document_is_written_indexed_and_openable() {
        let root = tempfile::tempdir().unwrap();
        let space = space(root.path());

        let opened = space.create("", "第一篇").unwrap();
        assert_eq!(opened.tree.title, "第一篇");
        assert_eq!(opened.tree.block_type, DocTree::KIND);
        assert!(opened.tree.children.is_empty());
        assert!(!opened.version.is_empty());
        assert!(
            root.path().join("第一篇.wemd").exists(),
            "文件名用标题，文件在空间根上"
        );
        assert_eq!(space.list().unwrap().len(), 1);
        assert_eq!(
            space.open(&opened.tree.id).unwrap(),
            opened,
            "打开拿到的和刚建的一样，版本号也一样"
        );
    }

    #[test]
    fn a_new_document_can_start_in_a_folder() {
        let root = tempfile::tempdir().unwrap();
        let space = space(root.path());

        let opened = space.create("资料/读书", "笔记").unwrap();
        assert!(
            root.path()
                .join("资料")
                .join("读书")
                .join("笔记.wemd")
                .exists()
        );
        assert_eq!(space.list().unwrap()[0].path, "资料/读书/笔记.wemd");
        assert_eq!(space.open(&opened.tree.id).unwrap(), opened);
    }

    #[test]
    fn folders_are_checked_before_anything_is_written() {
        let root = tempfile::tempdir().unwrap();
        let space = space(root.path());
        let outside = [
            "..",
            "../外面",
            "/根下",
            "assets",
            "widgets/plugins",
            ".隐藏",
            "./.git/x",
        ];
        for folder in outside {
            assert!(
                matches!(
                    space.create(folder, "甲"),
                    Err(SpaceError::BadFolder { .. })
                ),
                "{folder} 应被拒绝"
            );
        }
        if cfg!(windows) {
            assert!(
                matches!(
                    space.create("C:\\外面", "甲"),
                    Err(SpaceError::BadFolder { .. })
                ),
                "盘符开头的路径应被拒绝"
            );
        }
        assert!(space.list().unwrap().is_empty(), "什么都没写");
        assert_eq!(
            std::fs::read_dir(root.path()).unwrap().count(),
            0,
            "连文件夹都没建"
        );
    }

    #[test]
    fn renaming_a_document_renames_its_file_and_keeps_its_id() {
        let root = tempfile::tempdir().unwrap();
        save(root.path(), "甲.wemd", &package("d-a", "甲", "正文"));
        let space = space(root.path());
        space.scan().unwrap();

        let opened = space.rename("d-a", None, "乙").unwrap();
        assert_eq!(opened.tree.title, "乙");
        assert_eq!(opened.tree.id, "d-a", "ID 不变，引用它的链接不会断");
        assert!(root.path().join("乙.wemd").exists());
        assert!(!root.path().join("甲.wemd").exists(), "旧文件不在了");
        assert_eq!(space.list().unwrap()[0].path, "乙.wemd");
        assert_eq!(space.open("d-a").unwrap(), opened);
        assert_eq!(
            space.scan().unwrap().unchanged,
            1,
            "扫描认得这就是原来那一篇"
        );

        let same = space.rename("d-a", Some(&opened.version), "乙").unwrap();
        assert_eq!(same, opened, "标题没变，什么都没动");
    }

    #[test]
    fn a_new_document_with_a_taken_title_gets_a_number() {
        let root = tempfile::tempdir().unwrap();
        let space = space(root.path());
        space.create("", "甲").unwrap();
        space.create("", "甲").unwrap();

        let paths: Vec<String> = space
            .list()
            .unwrap()
            .into_iter()
            .map(|doc| doc.path)
            .collect();
        assert_eq!(
            paths,
            vec!["甲 (2).wemd".to_string(), "甲.wemd".to_string()]
        );
    }

    #[test]
    fn moving_a_document_moves_its_file() {
        let root = tempfile::tempdir().unwrap();
        save(root.path(), "甲.wemd", &package("d-a", "甲", "正文"));
        let space = space(root.path());
        space.scan().unwrap();
        let before = space.open("d-a").unwrap();

        let moved = space.move_to("d-a", Some(&before.version), "资料").unwrap();
        assert!(root.path().join("资料").join("甲.wemd").exists());
        assert!(!root.path().join("甲.wemd").exists());
        assert_eq!(space.list().unwrap()[0].path, "资料/甲.wemd");
        assert_eq!(space.open("d-a").unwrap(), moved);

        assert_eq!(
            space.move_to("d-a", None, "资料").unwrap(),
            moved,
            "已经在这个文件夹里，什么都没动"
        );
        assert!(matches!(
            space.move_to("d-a", None, "..").unwrap_err(),
            SpaceError::BadFolder { .. }
        ));
    }

    #[test]
    fn deleting_a_document_removes_its_file_and_its_rows() {
        let root = tempfile::tempdir().unwrap();
        save(root.path(), "甲.wemd", &package("d-a", "甲", "正文"));
        let space = space(root.path());
        space.scan().unwrap();
        let opened = space.open("d-a").unwrap();

        space.delete("d-a", Some(&opened.version)).unwrap();
        assert!(!root.path().join("甲.wemd").exists());
        assert!(space.list().unwrap().is_empty());
        assert!(matches!(
            space.open("d-a").unwrap_err(),
            SpaceError::UnknownDoc(_)
        ));
    }

    #[test]
    fn dropping_the_index_and_rescanning_gives_the_same_rows() {
        let root = tempfile::tempdir().unwrap();
        save(
            root.path(),
            "甲.wemd",
            &package("d-a", "甲", "工具系统的笔记"),
        );
        save(
            root.path(),
            "资料/乙.wemd",
            &package("d-b", "乙", "别的内容"),
        );
        let space = space(root.path());
        space.scan().unwrap();
        let before = space.list().unwrap();
        let hits_before = space.search("工具", None, 50).unwrap();

        space.index.clear().unwrap();
        assert!(space.list().unwrap().is_empty(), "索引已经清空");

        space.scan().unwrap();
        assert_eq!(
            space.list().unwrap(),
            before,
            "删掉索引重建之后，行和重建前一致"
        );
        assert_eq!(space.search("工具", None, 50).unwrap(), hits_before);
    }

    #[test]
    fn a_copied_file_is_reported_not_adopted() {
        let root = tempfile::tempdir().unwrap();
        save(root.path(), "甲.wemd", &package("d-a", "甲", "正文"));
        let space = space(root.path());
        space.scan().unwrap();
        // 手工复制了一份：两个文件里是同一篇文档
        std::fs::copy(
            root.path().join("甲.wemd"),
            root.path().join("甲 - 副本.wemd"),
        )
        .unwrap();

        for _ in 0..2 {
            let scan = space.scan().unwrap();
            assert_eq!(scan.duplicates, vec!["甲 - 副本.wemd".to_string()]);
            assert!(scan.relocated.is_empty(), "不能把它当成改名");
            let left = space.list().unwrap();
            assert_eq!(left.len(), 1);
            assert_eq!(left[0].path, "甲.wemd", "认的还是登记在案的那一个");
        }
    }

    #[test]
    fn a_file_name_never_overwrites_someone_elses_file() {
        let root = tempfile::tempdir().unwrap();
        let mut taken = BTreeSet::new();
        // 文件夹是空的：直接用标题
        assert_eq!(
            file_name(root.path(), Path::new(""), "甲", "d-a", &mut taken),
            "甲.wemd"
        );
        // 这一篇已经导出过一次。再导一轮，名单是新的，还是拿到同一个名字
        save(
            root.path(),
            "甲.wemd",
            &package("d-a", "随便什么标题", "正文"),
        );
        let mut next_round = BTreeSet::new();
        assert_eq!(
            file_name(root.path(), Path::new(""), "甲", "d-a", &mut next_round),
            "甲.wemd"
        );
        // 同名的是另一篇文档，或者不是文档包：往后排
        assert_eq!(
            file_name(root.path(), Path::new(""), "甲", "d-b", &mut next_round),
            "甲 (2).wemd"
        );
        std::fs::write(root.path().join("甲 (2).wemd"), "不是文档包").unwrap();
        assert_eq!(
            file_name(root.path(), Path::new(""), "甲", "d-c", &mut taken),
            "甲 (3).wemd"
        );
    }
}
