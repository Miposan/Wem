//! 知识库协议 — 客户端展示文档树、块树所需的数据模型
//!
//! Document / Block 是产品 / API / 前端 / agent 操作的对象，是客户端↔服务端共享的
//! 领域实体（契约）。这里只放「纯领域 struct + serde」，不依赖 Loro / 存储实现。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Block properties（类型相关属性的动态 map）
///
/// 不同 block_type 的属性举例：
/// - heading: { "level": 2 }
/// - code_block: { "language": "rust" }
/// - list: { "ordered": true }
/// - image: { "alt": "...", "width": 480, "caption": "..." }
/// - callout: { "emoji": "💡" }
pub type BlockProperties = serde_json::Map<String, serde_json::Value>;

/// Block 类型（三族：结构 / 叶子 / 资源引用）
///
/// block_type 是纯枚举，变体数据（heading.level / codeblock.language / list.ordered / ...）
/// 放在 Block.properties 里。类型标识与类型参数解耦的好处：
/// - 序列化简单（枚举是字符串，参数是动态 map）
/// - 转换（Turn into）容易——改 type 不动 properties
/// - 前端 / agent 处理统一
///
/// 注意：Document 不在这里——document 是文档树的通用节点（独立实体），
/// 不是 block。内容里引用别的 document 用 DocumentRef 块。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockType {
    // ─── 结构块（容器：装子 block，靠嵌套表达结构）────────
    /// 列表（ordered 在 properties）
    List,
    /// 列表项
    ListItem,
    /// 引用块
    Blockquote,
    /// 提示块（emoji 在 properties）
    Callout,

    // ─── 叶子块（content 存文本，不装子 block）────────────
    /// 标题（content 是标题文本；level 在 properties）
    ///
    /// 标题的管辖范围（它到下一个同级或更高级标题之间的块）由派生索引按
    /// 级别序列算出来，不做物理子块——有子块的话，折叠与「重写一节」都要搬子树
    Heading,
    /// 表格（content 是 markdown 表格源码；不拆行成块）
    Table,
    /// 段落
    Paragraph,
    /// 代码块（language 在 properties；content 是代码）
    CodeBlock,
    /// 数学公式块（content 是 LaTeX）
    MathBlock,
    /// 分割线
    ThematicBreak,

    // ─── 资源引用块（有 ref_id）────────────────────────
    /// 图片（ref_id = asset_token）
    Image,
    /// 音频（ref_id = asset_token）
    Audio,
    /// 视频（ref_id = asset_token）
    Video,
    /// 内嵌网页（ref_id = url）
    Iframe,
    /// 嵌入（ref_id = url）
    Embed,
    /// 通用文件（ref_id = file_id；正文流插文件）
    File,
    /// document 引用（ref_id = doc_id）
    DocumentRef,
    /// 数据库引用（ref_id = bitable_token；阶段占位）
    DatabaseRef,
}

impl BlockType {
    /// 是否结构块（容器：装子 block，靠嵌套表达结构；content 恒为 None）
    ///
    /// 目录对齐 markdown：容器只有列表三件套与引用/提示块。标题不在其中——
    /// 它靠级别序列管辖后面的兄弟块，不做父容器
    pub fn is_structural(self) -> bool {
        matches!(
            self,
            Self::List | Self::ListItem | Self::Blockquote | Self::Callout
        )
    }

    /// 是否叶子块（content 存文本，不装子 block）
    ///
    /// 标题与表格都在这里：标题的管辖范围是派生的（级别序列），表格整体存
    /// 源码不拆行——把它们当容器，容器校验就会拒绝设计内本来合法的用法
    pub fn is_leaf(self) -> bool {
        matches!(
            self,
            Self::Heading
                | Self::Table
                | Self::Paragraph
                | Self::CodeBlock
                | Self::MathBlock
                | Self::ThematicBreak
        )
    }

    /// 是否资源引用块（有 ref_id 指向外部资源）
    pub fn is_resource_ref(self) -> bool {
        matches!(
            self,
            Self::Image
                | Self::Audio
                | Self::Video
                | Self::Iframe
                | Self::Embed
                | Self::File
                | Self::DocumentRef
                | Self::DatabaseRef
        )
    }

    /// 内容是不是行内 Markdown
    ///
    /// 链接从这些内容里抽出来建反向索引，全文检索也只收这些。代码块、公式块和
    /// 分割线的内容是源码或者没有内容，不进这两样。列表项和提示块是容器，
    /// 但它们自己带一段文本。
    pub fn is_text(self) -> bool {
        matches!(
            self,
            Self::Heading | Self::Table | Self::Paragraph | Self::ListItem | Self::Callout
        )
    }

    /// 序列化标识（存进 LoroMap 的 block_type 字段、传输用）
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Heading => "heading",
            Self::List => "list",
            Self::ListItem => "list_item",
            Self::Blockquote => "blockquote",
            Self::Callout => "callout",
            Self::Table => "table",
            Self::Paragraph => "paragraph",
            Self::CodeBlock => "code_block",
            Self::MathBlock => "math_block",
            Self::ThematicBreak => "thematic_break",
            Self::Image => "image",
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Iframe => "iframe",
            Self::Embed => "embed",
            Self::File => "file",
            Self::DocumentRef => "document_ref",
            Self::DatabaseRef => "database_ref",
        }
    }

    /// 从序列化标识字符串解析（as_str 的逆操作）。未知标识返回 None。
    pub fn from_tag(s: &str) -> Option<Self> {
        serde_json::from_str(&format!("\"{s}\"")).ok()
    }
}

// ─── 块树：文件的形状，也是线的形状 ─────────────────────────────

/// 一篇文档的块树。根是文档本身。
///
/// 它同时是接口上传送的快照和前端拿到的类型，定义只有这一份。
/// 文档包的正文也是这棵树。文件里为了一条只写一个块，把属性平铺在块上，
/// 收拢和摊开由读写文件的那一层负责。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct DocTree {
    pub id: String,
    /// 根的类型，恒为 doc。写出来是为了和文件、和块的结构对得上。
    #[serde(rename = "type")]
    #[ts(rename = "type")]
    pub block_type: String,
    #[serde(default)]
    pub title: String,
    /// 根上的属性。
    #[serde(default)]
    #[ts(type = "Record<string, unknown>")]
    pub props: BlockProperties,
    #[serde(default)]
    pub children: Vec<BlockNode>,
}

impl DocTree {
    /// 根的类型名。
    pub const KIND: &'static str = "doc";

    /// 一篇没有内容的文档。
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            block_type: Self::KIND.to_string(),
            title: title.into(),
            props: BlockProperties::new(),
            children: Vec::new(),
        }
    }

    /// 按阅读顺序走一遍所有的块，父块在子块前面。
    pub fn blocks(&self) -> impl Iterator<Item = &BlockNode> {
        let mut stack: Vec<&BlockNode> = self.children.iter().rev().collect();
        std::iter::from_fn(move || {
            let node = stack.pop()?;
            stack.extend(node.children.iter().rev());
            Some(node)
        })
    }

    /// 按 ID 找一个块。文档根不算块，找不到返回 None。
    pub fn get(&self, id: &str) -> Option<&BlockNode> {
        self.blocks().find(|node| node.id == id)
    }

    /// 按 ID 找一个块，拿到可以改的引用。
    pub fn get_mut(&mut self, id: &str) -> Option<&mut BlockNode> {
        find_mut(&mut self.children, id)
    }

    /// 一个块的父块。顶层块没有父块，找不到这个块也一样，都返回 None。
    pub fn parent_of(&self, id: &str) -> Option<&BlockNode> {
        parent_in(&self.children, id)
    }

    /// ancestor 是不是 id 的祖先。块算自己的祖先。
    pub fn contains(&self, ancestor: &str, id: &str) -> bool {
        self.get(ancestor).is_some_and(|root| subtree_has(root, id))
    }
}

/// 树里的一个块。
///
/// 键名和字段名不一致的有两处：block_type 的键是 type，reference 的键是 ref。
/// 没有正文、没有引用的时候，这两个键不出现。
///
/// 改名和可省在 serde 和 ts-rs 两边各写一遍，不是重复。ts-rs 只认得一部分 serde 属性，
/// 碰到不认识的会把那个字段上的 serde 属性整条丢掉，所以不能指望它自己跟过来。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct BlockNode {
    pub id: String,
    /// 类型名，和 BlockType 一致，是 snake_case。
    #[serde(rename = "type")]
    #[ts(rename = "type")]
    pub block_type: String,
    /// 文本内容。文本块里是行内 Markdown，代码块、公式块和渲染块里是源码。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub content: Option<String>,
    /// 指向资源或别的块，用在图片、音视频这类引用块上。
    #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
    #[ts(rename = "ref", optional)]
    pub reference: Option<String>,
    /// 类型相关的属性。
    #[serde(default)]
    #[ts(type = "Record<string, unknown>")]
    pub props: BlockProperties,
    #[serde(default)]
    pub children: Vec<BlockNode>,
}

/// 把一个块放到哪里。插入和移动都用它。
///
/// parent 是要挂进去的父块，不给就是文档根。after 和 before 是同一层里的锚点，
/// 都不给就排到最后。两个都给时 after 优先。锚点必须是那个父块自己的孩子。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Position {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub after: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub before: Option<String>,
}

/// content 和 reference 的三种情况在线上是这样分的：键不出现是不动，null 是清掉，
/// 字符串是设成它。serde 默认把 null 读成「没有这个键」，前两种就分不出来了，所以自己读。
fn untouched_or_cleared_or_set<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    // 键不出现时 serde 走的是 default，不会进到这里。进来的至少是「清掉」
    Ok(Some(Option::deserialize(deserializer)?))
}

/// 要改一个块的哪些地方。没给的不动。
///
/// content 和 reference 有三种情况：不给是不动，给字符串是设成它，给 null 是清掉。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
pub struct BlockChange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub block_type: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "untouched_or_cleared_or_set"
    )]
    #[ts(optional)]
    pub content: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "untouched_or_cleared_or_set"
    )]
    #[ts(optional)]
    pub reference: Option<Option<String>>,
    /// 设进去的属性，同名覆盖。
    #[serde(default)]
    #[ts(type = "Record<string, unknown>")]
    pub set_props: BlockProperties,
    /// 删掉的属性。
    #[serde(default)]
    pub remove_props: Vec<String>,
}

// ─── 接口上传的形状 ───────────────────────────────────────────────

/// 文档列表里的一篇。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DocumentSummary {
    pub doc_id: String,
    pub title: String,
    /// 在空间的哪个文件夹里，相对空间根，用斜杠分隔。在根上的是空串。
    pub folder: String,
}

/// 打开一篇文档，或者改完它之后拿到的：整棵树，和这一版的版本号。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct DocumentSnapshot {
    pub document: DocTree,
    /// 这一版的版本号。再改这篇文档的时候带上它，文档此后被别人改过就会被拒绝。
    pub version: String,
}

/// 一条搜索命中：哪个块，在哪篇，和它的正文。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SearchHit {
    pub block_id: String,
    pub doc_id: String,
    pub body: String,
}

fn find_mut<'a>(nodes: &'a mut [BlockNode], id: &str) -> Option<&'a mut BlockNode> {
    for node in nodes {
        if node.id == id {
            return Some(node);
        }
        if let Some(found) = find_mut(&mut node.children, id) {
            return Some(found);
        }
    }
    None
}

fn parent_in<'a>(nodes: &'a [BlockNode], id: &str) -> Option<&'a BlockNode> {
    nodes
        .iter()
        .find(|node| node.children.iter().any(|child| child.id == id))
        .or_else(|| {
            nodes
                .iter()
                .filter_map(|node| parent_in(&node.children, id))
                .next()
        })
}

fn subtree_has(node: &BlockNode, id: &str) -> bool {
    node.id == id || node.children.iter().any(|child| subtree_has(child, id))
}

#[cfg(test)]
mod tests {
    use super::BlockType;

    /// content 有三种情况：键不出现是不动，null 是清掉，字符串是设成它
    #[test]
    fn a_change_tells_apart_untouched_and_cleared() {
        let untouched: super::BlockChange = serde_json::from_str("{}").unwrap();
        assert_eq!(untouched.content, None);
        let cleared: super::BlockChange = serde_json::from_str(r#"{"content":null}"#).unwrap();
        assert_eq!(cleared.content, Some(None));
        let set: super::BlockChange = serde_json::from_str(r#"{"content":"正文"}"#).unwrap();
        assert_eq!(set.content, Some(Some("正文".to_string())));
        assert_eq!(
            serde_json::to_value(&untouched).unwrap(),
            serde_json::json!({ "set_props": {}, "remove_props": [] }),
            "不动的那种写回去时不占键"
        );
    }

    /// 全部变体。新增类型忘了归族时，下面的完备性测试会失败
    const ALL: [BlockType; 18] = [
        BlockType::Heading,
        BlockType::List,
        BlockType::ListItem,
        BlockType::Blockquote,
        BlockType::Callout,
        BlockType::Table,
        BlockType::Paragraph,
        BlockType::CodeBlock,
        BlockType::MathBlock,
        BlockType::ThematicBreak,
        BlockType::Image,
        BlockType::Audio,
        BlockType::Video,
        BlockType::Iframe,
        BlockType::Embed,
        BlockType::File,
        BlockType::DocumentRef,
        BlockType::DatabaseRef,
    ];

    /// 三族（结构 / 叶子 / 资源引用）互斥且完备：每个类型恰好落进一族。
    /// 有类型两族都不进，前端按族分派渲染时就会漏掉它
    #[test]
    fn every_type_belongs_to_exactly_one_family() {
        for t in ALL {
            let families = [t.is_structural(), t.is_leaf(), t.is_resource_ref()]
                .into_iter()
                .filter(|hit| *hit)
                .count();
            assert_eq!(families, 1, "{t:?} 必须且只能属于一族");
        }
    }

    /// 标题与表格是叶子（块模型设计：标题管辖范围派生自级别序列，表格整体
    /// 存源码）。判反了会把「标题/表格当父容器」当成合法
    #[test]
    fn heading_and_table_are_leaves_not_containers() {
        for t in [BlockType::Heading, BlockType::Table] {
            assert!(t.is_leaf(), "{t:?} 是叶子");
            assert!(!t.is_structural(), "{t:?} 不是容器");
        }
    }

    /// 容器 = 列表三件套 + 引用 + 提示（markdown 原生块 + callout 约定）
    #[test]
    fn containers_are_the_nesting_blocks() {
        for t in [
            BlockType::List,
            BlockType::ListItem,
            BlockType::Blockquote,
            BlockType::Callout,
        ] {
            assert!(t.is_structural(), "{t:?} 是容器");
            assert!(!t.is_leaf(), "{t:?} 不是叶子");
        }
    }
}
