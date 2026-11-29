//! 文档对象：块的树、块 ID 到位置的映射、文档属性、附件、认不出的部分；以及按 ID 或
//! 按位置取块、取子树、取标题大纲。

use std::collections::{BTreeMap, HashMap};

use serde_json::{Map, Value};

use crate::archive::Entry;
use crate::block::{Block, Blocks};

// ─── 认不出的部分 ─────────────────────────────────────────────────

/// 包里有、我们不认识、写回时必须原样带回去的东西。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Unrecognized {
    /// 清单上多出来的键。
    pub manifest_keys: Map<String, Value>,
    /// 不是清单、正文、资源的 zip 条目。
    pub entries: Vec<Entry>,
}

// ─── 附件 ─────────────────────────────────────────────────────────

/// 资源在包里的目录。
pub(super) const ASSET_DIR: &str = "assets/";

/// 资源的 ID：内容 SHA-256 的前 128 位，32 个小写十六进制字符。
///
/// 这里只认形状，不重算哈希：算哈希要用 sha2，wem-doc 的依赖清单里没有它，校验由放
/// 资源进来的那一方做。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AssetId(String);

impl AssetId {
    /// 从 32 个小写十六进制字符读回来。别的一概不认。
    pub fn from_hex(text: &str) -> Option<Self> {
        let is_hex = |byte: u8| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte);
        (text.len() == 32 && text.bytes().all(is_hex)).then(|| Self(text.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// 条目名：assets/<id>.<扩展名>
    pub fn entry_name(&self, extension: &str) -> String {
        format!("{ASSET_DIR}{}.{extension}", self.0)
    }
}

/// 一份资源的内容和扩展名。条目名由两者定出来。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub extension: String,
    pub bytes: Vec<u8>,
}

/// 从条目名取出资源 ID 和扩展名。传入的名字不带 assets/ 前缀。
pub(super) fn asset_of_entry_name(name: &str) -> Option<(AssetId, String)> {
    let (id, extension) = name.split_once('.')?;
    if extension.is_empty() || !extension.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return None;
    }
    Some((AssetId::from_hex(id)?, extension.to_string()))
}

// ─── 文档 ─────────────────────────────────────────────────────────

/// 一篇文档。
///
/// 块按文件里的容器结构存放：顶层块各带自己的子树。块 ID 到位置的映射在构造时建一次，
/// 之后按 ID 取块是常数时间，改一块只沿它的位置走一遍，不重新解析整篇。
///
/// 位置是从顶层开始的一串下标，每一步是块在该层兄弟里的下标；它由树的结构唯一确定，
/// 和文件里的嵌套一一对应。
///
/// 位置表必须和树同步，所以字段私有：树只能由 parse 建、由 edit 改。
///
/// 版本两级：文档一个，块各一个（见 edit）。文件里不存版本，它只在一次打开的生命周期里
/// 有意义。
#[derive(Debug, PartialEq)]
pub struct Document {
    id: String,
    title: String,
    props: Map<String, Value>,
    blocks: Vec<Block>,
    /// 块 ID → 位置。和 blocks 一起建、一起变。
    index: HashMap<String, Vec<usize>>,
    assets: BTreeMap<AssetId, Asset>,
    unrecognized: Unrecognized,
    revision: u64,
}

impl Document {
    /// 只由 parse 调用：树和位置表必须一起建起来。
    pub(super) fn new(
        id: String,
        title: String,
        props: Map<String, Value>,
        blocks: Vec<Block>,
        assets: BTreeMap<AssetId, Asset>,
        unrecognized: Unrecognized,
    ) -> Self {
        let index = positions(&blocks);
        Self {
            id,
            title,
            props,
            blocks,
            index,
            assets,
            unrecognized,
            revision: 0,
        }
    }

    // ─── 文档属性 ─────────────────────────────────────────────

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    /// 文档属性：根块上除 id、title、children 之外的键。
    pub fn props(&self) -> &Map<String, Value> {
        &self.props
    }

    /// 顶层块，文件里的顺序。
    pub fn blocks(&self) -> &[Block] {
        &self.blocks
    }

    pub fn assets(&self) -> &BTreeMap<AssetId, Asset> {
        &self.assets
    }

    pub fn asset(&self, id: &AssetId) -> Option<&Asset> {
        self.assets.get(id)
    }

    pub fn unrecognized(&self) -> &Unrecognized {
        &self.unrecognized
    }

    /// 文档的第几代。每改一次加一。
    pub fn revision(&self) -> u64 {
        self.revision
    }

    // ─── 查询 ─────────────────────────────────────────────────

    /// 按 ID 取块：先查位置表（常数时间），再沿位置走下去（长度是树的深度）。
    pub fn block(&self, id: &str) -> Option<&Block> {
        self.block_at(self.position(id)?)
    }

    /// 块的位置。
    pub fn position(&self, id: &str) -> Option<&[usize]> {
        self.index.get(id).map(Vec::as_slice)
    }

    /// 按位置取块。位置由 position 给出。
    pub fn block_at(&self, position: &[usize]) -> Option<&Block> {
        let (last, prefix) = position.split_last()?;
        let mut siblings = self.blocks.as_slice();
        for step in prefix {
            siblings = siblings.get(*step)?.children.as_slice();
        }
        siblings.get(*last)
    }

    /// 全篇的块，前序遍历：父块在子块前面，兄弟按文件里的顺序。
    pub fn iter(&self) -> Blocks<'_> {
        Blocks::new(&self.blocks)
    }

    /// 取一棵子树，含这一块自己。
    pub fn subtree(&self, id: &str) -> Option<Blocks<'_>> {
        Some(Blocks::new(std::slice::from_ref(self.block(id)?)))
    }

    /// 标题大纲：按文档顺序列出所有标题块，级别用 Block::heading_level 取。
    pub fn headings(&self) -> Vec<&Block> {
        self.iter().filter(|block| block.is_heading()).collect()
    }

    // ─── 给 edit 用的部分 ─────────────────────────────────────

    pub(crate) fn block_mut(&mut self, position: &[usize]) -> Option<&mut Block> {
        let (last, prefix) = position.split_last()?;
        let mut siblings = self.blocks.as_mut_slice();
        for step in prefix {
            siblings = siblings.get_mut(*step)?.children.as_mut_slice();
        }
        siblings.get_mut(*last)
    }

    pub(crate) fn bump_revision(&mut self) {
        self.revision += 1;
    }
}

/// 块 ID 到位置的表。同一个 ID 出现两次时后一次覆盖，但这种文件在 parse 就被拒绝了。
fn positions(blocks: &[Block]) -> HashMap<String, Vec<usize>> {
    fn walk(blocks: &[Block], path: &mut Vec<usize>, map: &mut HashMap<String, Vec<usize>>) {
        for (index, block) in blocks.iter().enumerate() {
            path.push(index);
            map.insert(block.id.clone(), path.clone());
            walk(&block.children, path, map);
            path.pop();
        }
    }

    let mut map = HashMap::new();
    walk(blocks, &mut Vec::new(), &mut map);
    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{NESTED, document};

    #[test]
    fn a_block_is_found_by_its_id_and_by_its_position() {
        let document = document(NESTED);
        for (id, position) in [
            ("p0", vec![0]),
            ("l1", vec![1]),
            ("i1", vec![1, 0]),
            ("i2", vec![1, 1]),
            ("p2", vec![1, 1, 0]),
            ("p3", vec![2]),
        ] {
            assert_eq!(
                document.position(id),
                Some(position.as_slice()),
                "{id} 的位置"
            );
            assert_eq!(
                document.block_at(&position).map(|block| block.id.as_str()),
                Some(id)
            );
            assert_eq!(document.block(id).map(|block| block.id.as_str()), Some(id));
        }
        assert_eq!(document.position("nope"), None);
        assert_eq!(document.block("nope"), None);
        assert_eq!(document.block_at(&[9]), None);
        assert_eq!(document.block_at(&[]), None);
    }

    #[test]
    fn a_subtree_yields_its_own_blocks_with_the_parent_first() {
        let document = document(NESTED);
        let subtree: Vec<&str> = document
            .subtree("l1")
            .expect("列表在文档里")
            .map(|block| block.id.as_str())
            .collect();
        assert_eq!(subtree, vec!["l1", "i1", "i2", "p2"]);
        let all: Vec<&str> = document.iter().map(|block| block.id.as_str()).collect();
        assert_eq!(all, vec!["p0", "l1", "i1", "i2", "p2", "p3"]);
        assert!(document.subtree("nope").is_none());
    }

    #[test]
    fn the_title_and_the_root_props_come_from_the_root_block() {
        let document = document(NESTED);
        assert_eq!(document.id(), "d1");
        assert_eq!(document.title(), "笔记");
        assert!(document.props().is_empty(), "根上只有 title");
    }

    #[test]
    fn an_asset_is_found_by_its_id() {
        let document = document(NESTED);
        assert!(document.assets().is_empty());
        assert_eq!(
            document.asset(&AssetId::from_hex(&"0".repeat(32)).expect("是 32 个十六进制字符")),
            None
        );
    }

    #[test]
    fn an_asset_id_is_32_lowercase_hex_characters() {
        let id = AssetId::from_hex("9f2c7b04d1e6a3c85b0f7d2e4a69c1b3").expect("合法的 ID");
        assert_eq!(
            id.entry_name("png"),
            "assets/9f2c7b04d1e6a3c85b0f7d2e4a69c1b3.png"
        );
        assert_eq!(id.as_str(), "9f2c7b04d1e6a3c85b0f7d2e4a69c1b3");
        assert_eq!(AssetId::from_hex("00"), None, "长度不对");
        assert_eq!(
            AssetId::from_hex(&"9F2C7B04D1E6A3C85B0F7D2E4A69C1B3"),
            None,
            "只认小写"
        );
        assert_eq!(
            asset_of_entry_name("readme.txt"),
            None,
            "不是资源 ID 的名字不认"
        );
        assert_eq!(
            asset_of_entry_name(&format!("{}.png", "a".repeat(32))),
            Some((
                AssetId::from_hex(&"a".repeat(32)).expect("合法的 ID"),
                "png".to_string()
            ))
        );
    }
}
