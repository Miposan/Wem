//! 文档在工作空间里的来去：新建、改标题、换文件夹、删除。
//! 每个动作都是一次存盘加一次重建索引，文件名按标题定。

use std::collections::BTreeSet;
use std::path::Path;

use crate::wemd::{DocTree, Package, new_id};
use wem_protocol::wire::knowledge::DocumentSnapshot;

use super::WorkspaceError;
use super::naming::{file_name, folder_of, folder_path};
use super::open::Workspace;
use super::scan::relative_string;

impl Workspace {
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
}
