//! 一篇文档的读与改：打开、按块 ID 取块、在树上改、放进和取出资源。都落在这一篇的包上。

use std::collections::BTreeMap;
use std::path::Path;

use crate::editing::OpError;
use crate::index::DocEntry;
use crate::index::rows::{self, DocRows};
use crate::wemd::{Asset, AssetId, DocTree, Package, PackageError};
use wem_protocol::wire::knowledge::{AssetsPutResult, BlockLookup, DocumentSnapshot};

use super::WorkspaceError;
use super::open::Workspace;
use super::scan::file_facts;

impl Workspace {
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

    /// 把一个包算成索引行。树不合法时这里就会报错。
    pub(super) fn rows(&self, package: &Package, path: &str) -> Result<DocRows, WorkspaceError> {
        rows::of(package).map_err(|source| WorkspaceError::Package {
            path: path.to_string(),
            source: PackageError::Body(source),
        })
    }

    /// 存盘之后重建这一篇的索引，交回这一版的快照。文件的时间按存盘之后的算。
    pub(super) fn reindex(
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
    pub(super) fn open_checked(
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
    pub(super) fn opened(
        &self,
        package: &Package,
        path: &str,
    ) -> Result<DocumentSnapshot, WorkspaceError> {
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
}
