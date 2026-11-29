//! 文档对象：块的树、块 ID 到位置的映射、文档属性、附件、认不出的部分；以及按 ID 或
//! 按位置取块、取子树、取标题大纲。

use std::collections::{BTreeMap, HashMap, VecDeque};

use serde_json::{Map, Value};

use crate::archive::Entry;
use crate::block::{Block, Blocks};
use crate::edit::Step;
use crate::reserve::Reservation;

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
#[derive(Debug)]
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
    /// 最近几次提交的逆动作，撤销用。运行期状态，不写进文件。
    pub(crate) history: VecDeque<Vec<Step>>,
    /// 现在的占位。只在这一次打开的内存里，不写进文件。
    pub(crate) holds: Vec<Reservation>,
}

/// 文档等价看内容和版本：块树、属性、附件、认不出的部分、文档的版本。
///
/// 占位与撤销记录是这一次打开的运行期状态，不参与比较——两篇内容一样的文档不该因为谁提交
/// 过、谁占着而判为不同；位置表由块树推出来，也不比。
impl PartialEq for Document {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.title == other.title
            && self.props == other.props
            && self.blocks == other.blocks
            && self.assets == other.assets
            && self.unrecognized == other.unrecognized
            && self.revision == other.revision
    }
}

impl Document {
    /// 用零件拼一篇文档：写路径用，读路径走 parse。
    ///
    /// 位置表在这里建，所以树只能从这里进、由 edit 改。调用方保证每个块的 ID 非空且互不
    /// 相同——拼坏的树写出去，别人读不回来。
    pub fn new(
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
            history: VecDeque::new(),
            holds: Vec::new(),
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

    // ─── 给 edit 用的增量改树 ─────────────────────────────────

    /// 某一层的兄弟。位置来自位置表。
    pub(crate) fn children(&self, parent: &[usize]) -> Option<&[Block]> {
        children_at(&self.blocks, parent)
    }

    /// 位置上那一块的 id。
    pub(crate) fn id_at(&self, path: &[usize]) -> Option<&str> {
        self.block_at(path).map(|block| block.id.as_str())
    }

    /// 改一块的正文，返回它原来的正文（撤销要照抄回去）。
    pub(crate) fn write_content(
        &mut self,
        path: &[usize],
        content: Option<String>,
    ) -> Option<String> {
        // 位置表里的位置一定在树上
        let block = self.block_mut(path).expect("位置表里的位置一定在树上");
        std::mem::replace(&mut block.content, content)
    }

    /// 摘掉 parent 下第 index 块，连它的子树。
    ///
    /// 位置必须来自位置表：树和位置表不同步是记账的 bug，直接崩比悄悄改坏文档好。
    pub(crate) fn detach(&mut self, parent: &[usize], index: usize) -> Block {
        let siblings = children_at_mut(&mut self.blocks, parent).expect("位置表里的位置一定在树上");
        let block = siblings.remove(index);
        // 摘出去的子树不在文档里了，位置表里的记录一并抹掉；留在里面会让按 ID 取块取到
        // 一个不在树上的位置
        for id in Blocks::new(std::slice::from_ref(&block)).map(|block| block.id.as_str()) {
            self.index.remove(id);
        }
        reindex(&self.blocks, parent, index, &mut self.index);
        block
    }

    /// 把一棵子树放进 parent 下第 index 位。位置同样来自位置表。
    pub(crate) fn attach(&mut self, parent: &[usize], index: usize, block: Block) {
        let siblings = children_at_mut(&mut self.blocks, parent).expect("位置表里的位置一定在树上");
        siblings.insert(index, block);
        reindex(&self.blocks, parent, index, &mut self.index);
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

/// 某一层的兄弟。parent 为空是顶层。
fn children_at<'a>(blocks: &'a [Block], parent: &[usize]) -> Option<&'a [Block]> {
    let mut siblings = blocks;
    for step in parent {
        siblings = &siblings.get(*step)?.children;
    }
    Some(siblings)
}

fn children_at_mut<'a>(blocks: &'a mut Vec<Block>, parent: &[usize]) -> Option<&'a mut Vec<Block>> {
    let mut siblings = blocks;
    for step in parent {
        siblings = &mut siblings.get_mut(*step)?.children;
    }
    Some(siblings)
}

/// 从第 from 块起重算这一层兄弟及其子树的位置：改了兄弟的个数，后面每一块的位置都要跟着变。
fn reindex(
    blocks: &[Block],
    parent: &[usize],
    from: usize,
    index: &mut HashMap<String, Vec<usize>>,
) {
    let Some(siblings) = children_at(blocks, parent) else {
        return;
    };
    for (offset, block) in siblings.iter().enumerate().skip(from) {
        let mut path = parent.to_vec();
        path.push(offset);
        record(block, &path, index);
    }
}

/// 记下一棵子树的每一块的位置。
fn record(block: &Block, path: &[usize], index: &mut HashMap<String, Vec<usize>>) {
    index.insert(block.id.clone(), path.to_vec());
    for (offset, child) in block.children.iter().enumerate() {
        let mut child_path = path.to_vec();
        child_path.push(offset);
        record(child, &child_path, index);
    }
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
            AssetId::from_hex("9F2C7B04D1E6A3C85B0F7D2E4A69C1B3"),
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
