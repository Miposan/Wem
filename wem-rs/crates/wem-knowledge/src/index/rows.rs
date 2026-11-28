//! 索引行：从一个文档包算出索引库要存的行。
//!
//! 这是一个纯函数，不碰数据库：输入一个包，输出这篇文档的全部行。写库在索引库
//! 那一层，按篇替换。
//!
//! 索引只回答「查得快」，不存任何删掉之后算不回来的东西。块的正文只在包里，
//! 这里只有定位和结构。链接从 ref 字段和行内链接里抽出来，全文条目从文本块里来。
//! 位置就是一个整数：df 是阅读顺序，一棵子树是一段连续的区间。

use sha2::{Digest, Sha256};
use wem_protocol::wire::knowledge::DocTree;

use crate::wemd::{BlockNode, BlockType, BodyError, Package, canonical};

// ─── 行 ──────────────────────────────────────────────────────────

/// 一篇文档索引出来的全部行。
#[derive(Debug, Clone, PartialEq)]
pub struct DocRows {
    pub doc_id: String,
    pub title: String,
    /// 正文规范形式的哈希。扫描工作空间时靠它判断一篇要不要重建索引。
    pub content_hash: String,
    pub blocks: Vec<BlockRow>,
    pub refs: Vec<RefRow>,
    /// 全文检索的条目，每个文本块一条。
    pub search: Vec<SearchRow>,
}

/// 一个块在树里的位置。正文不在这里，取内容要回到包里。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockRow {
    pub block_id: String,
    /// 父块的 ID，顶层块没有。
    pub parent_id: Option<String>,
    /// 阅读顺序，从 0 起，父块排在子块前面。
    pub df: u32,
    /// 祖先的层数，顶层块是 0。
    pub depth: u16,
    pub block_type: String,
    /// 属性，JSON 文本。
    pub props: String,
}

/// 一个块指向别的什么东西。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefRow {
    pub target: String,
    pub kind: RefKind,
    /// 发起引用的块。
    pub from: String,
}

/// 引用的目标是什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RefKind {
    Doc,
    Block,
    Asset,
}

impl RefKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Doc => "doc",
            Self::Block => "block",
            Self::Asset => "asset",
        }
    }
}

/// 一条全文检索的条目：哪个块，正文是什么。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchRow {
    pub block_id: String,
    pub body: String,
}

// ─── 从包算出行 ──────────────────────────────────────────────────

/// 从一个包算出索引行。包里的树不合法时返回错误，和保存用同一个判据。
pub fn of(package: &Package) -> Result<DocRows, BodyError> {
    let mut out = Rows {
        next_df: 0,
        blocks: Vec::new(),
        refs: Vec::new(),
        search: Vec::new(),
    };
    for child in &package.doc.children {
        walk(child, None, 0, &mut out);
    }
    Ok(DocRows {
        doc_id: package.doc.id.clone(),
        title: package.doc.title.clone(),
        content_hash: content_hash(&package.doc)?,
        blocks: out.blocks,
        refs: out.refs,
        search: out.search,
    })
}

/// 正文规范形式的哈希，也就是文档的版本号。只用它的时候不必把整篇的索引行都算出来。
pub fn content_hash(tree: &DocTree) -> Result<String, BodyError> {
    Ok(short_hash(&canonical(tree)?))
}

struct Rows {
    next_df: u32,
    blocks: Vec<BlockRow>,
    refs: Vec<RefRow>,
    search: Vec<SearchRow>,
}

fn walk(node: &BlockNode, parent_id: Option<&str>, depth: u16, out: &mut Rows) {
    let block_type = BlockType::from_tag(&node.block_type);
    out.blocks.push(BlockRow {
        block_id: node.id.clone(),
        parent_id: parent_id.map(str::to_string),
        df: out.next_df,
        depth,
        block_type: node.block_type.clone(),
        props: serde_json::Value::Object(node.props.clone()).to_string(),
    });
    out.next_df += 1;

    if let Some((kind, target)) = reference_of(node, block_type) {
        out.refs.push(RefRow {
            target,
            kind,
            from: node.id.clone(),
        });
    }
    if block_type.is_some_and(BlockType::is_text) {
        let body = node.content.as_deref().unwrap_or("");
        out.search.push(SearchRow {
            block_id: node.id.clone(),
            body: body.to_string(),
        });
        out.refs.extend(links(body).map(|(kind, target)| RefRow {
            target,
            kind,
            from: node.id.clone(),
        }));
    }
    for child in &node.children {
        walk(child, Some(&node.id), depth + 1, out);
    }
}

/// ref 字段指的是什么，由块类型决定。指向外部地址的不进索引。
fn reference_of(node: &BlockNode, block_type: Option<BlockType>) -> Option<(RefKind, String)> {
    let target = node.reference.as_deref()?;
    Some(match block_type? {
        BlockType::Image | BlockType::Audio | BlockType::Video | BlockType::File => {
            (RefKind::Asset, target.to_string())
        }
        BlockType::DocumentRef => (RefKind::Doc, target.to_string()),
        BlockType::Embed => match parse_target(target) {
            Some(found) => found,
            // 不带协议的当作块 ID
            None if !target.contains("://") => (RefKind::Block, target.to_string()),
            None => return None,
        },
        // iframe 指向外部网页，不进索引
        _ => return None,
    })
}

/// 从一段行内 Markdown 里取出链接和图片的目标。
fn links(body: &str) -> impl Iterator<Item = (RefKind, String)> + '_ {
    pulldown_cmark::Parser::new_ext(body, pulldown_cmark::Options::ENABLE_TABLES).filter_map(
        |event| match event {
            pulldown_cmark::Event::Start(pulldown_cmark::Tag::Link { dest_url, .. })
            | pulldown_cmark::Event::Start(pulldown_cmark::Tag::Image { dest_url, .. }) => {
                parse_target(&dest_url)
            }
            _ => None,
        },
    )
}

/// wem 协议的地址：wem://doc/<id>、wem://block/<id>、wem://asset/<id>。
fn parse_target(url: &str) -> Option<(RefKind, String)> {
    let rest = url.strip_prefix("wem://")?;
    let (kind, id) = rest.split_once('/')?;
    let kind = match kind {
        "doc" => RefKind::Doc,
        "block" => RefKind::Block,
        "asset" => RefKind::Asset,
        _ => return None,
    };
    if id.is_empty() || id.contains('/') {
        return None;
    }
    Some((kind, id.to_string()))
}

/// 正文哈希取前 128 位，写成 32 个十六进制字符。
fn short_hash(text: &str) -> String {
    Sha256::digest(text.as_bytes())[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;
    use crate::wemd::{Asset, AssetId, parse};

    /// 标题、带链接的段落、代码块、两项的列表、图片、文档引用，和一个展示块
    fn package() -> Package {
        let asset = AssetId::of(b"picture");
        let text = format!(
            r#"{{"id":"d1","type":"doc","title":"索引样例","children":[
  {{"id":"h1","type":"heading","content":"标题","level":1}},
  {{"id":"p1","type":"paragraph","content":"见 [存储篇](wem://doc/d2) 和 [这一段](wem://block/h1)，图见 ![示意图](wem://asset/{asset})，还有 [外链](https://example.com)。"}},
  {{"id":"c1","type":"code_block","content":"[假的链接](wem://doc/nope)"}},
  {{"id":"l1","type":"list","ordered":false,"children":[
    {{"id":"i1","type":"list_item","content":"第一项"}},
    {{"id":"i2","type":"list_item","content":"第二项"}}
  ]}},
  {{"id":"a1","type":"image","ref":"{asset}"}},
  {{"id":"r1","type":"document_ref","ref":"d9"}},
  {{"id":"x1","type":"render","content":"{{}}"}}
]}}
"#,
            asset = asset.hex()
        );
        let mut package = Package::new(parse(&text).unwrap());
        package
            .assets
            .insert(asset, Asset::new(b"picture".to_vec(), None));
        package
    }

    #[test]
    fn blocks_are_numbered_in_reading_order_with_their_place_in_the_tree() {
        let rows = of(&package()).unwrap();
        let places: Vec<(&str, Option<&str>, u32, u16)> = rows
            .blocks
            .iter()
            .map(|row| {
                (
                    row.block_id.as_str(),
                    row.parent_id.as_deref(),
                    row.df,
                    row.depth,
                )
            })
            .collect();
        assert_eq!(
            places,
            vec![
                ("h1", None, 0, 0),
                ("p1", None, 1, 0),
                ("c1", None, 2, 0),
                ("l1", None, 3, 0),
                ("i1", Some("l1"), 4, 1),
                ("i2", Some("l1"), 5, 1),
                ("a1", None, 6, 0),
                ("r1", None, 7, 0),
                ("x1", None, 8, 0),
            ]
        );
        let heading = &rows.blocks[0];
        assert_eq!(heading.block_type, "heading");
        assert_eq!(heading.props, r#"{"level":1}"#);
        assert_eq!(rows.doc_id, "d1");
        assert_eq!(rows.title, "索引样例");
    }

    #[test]
    fn references_come_from_the_ref_field_and_from_inline_links() {
        let asset = AssetId::of(b"picture").hex();
        let rows = of(&package()).unwrap();
        let refs: BTreeSet<(&str, &str, &str)> = rows
            .refs
            .iter()
            .map(|row| (row.kind.as_str(), row.target.as_str(), row.from.as_str()))
            .collect();
        assert_eq!(
            refs,
            BTreeSet::from([
                ("doc", "d2", "p1"),
                ("block", "h1", "p1"),
                ("asset", asset.as_str(), "p1"),
                ("asset", asset.as_str(), "a1"),
                ("doc", "d9", "r1"),
            ]),
            "外链不进索引，代码块里的链接也不进"
        );
    }

    #[test]
    fn full_text_entries_hold_text_blocks_only() {
        let rows = of(&package()).unwrap();
        let ids: Vec<&str> = rows
            .search
            .iter()
            .map(|row| row.block_id.as_str())
            .collect();
        assert_eq!(ids, vec!["h1", "p1", "i1", "i2"]);
        assert_eq!(rows.search[0].body, "标题");
    }

    #[test]
    fn the_hash_follows_the_canonical_text() {
        let mut package = package();
        let before = of(&package).unwrap().content_hash;
        assert_eq!(before.len(), 32);
        assert!(before.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_eq!(content_hash(&package.doc).unwrap(), before);
        package.doc.children[0].content = Some("改过的标题".to_string());
        assert_ne!(of(&package).unwrap().content_hash, before);
    }

    #[test]
    fn a_broken_tree_is_not_indexed() {
        let mut package = package();
        let again = package.doc.children[0].clone();
        package.doc.children.push(again);
        assert!(of(&package).is_err());
    }
}
