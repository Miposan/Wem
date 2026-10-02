//! 块 ↔ Markdown 双向转换
//!
//! 编辑/显示用 Markdown 源码，存储用结构化块（类型从语法推导）：
//! - blocks_to_markdown：块 → Markdown（打开文档时）
//! - markdown_to_blocks：Markdown → 块（保存时，类型从语法推导）
//! - reconcile_ids：新旧块按顺序匹配，相同 type+content 保留原块 ID（引用不断）
//!
//! 块类型 = Markdown 语法结构：#  → heading、-  → list_item（缩进→indent）、
//!  `  → code_block、>  → blockquote、--- → thematic_break、其他 → paragraph。

use wem_protocol::knowledge::{Block, BlockProperties, BlockType};

/// 解析产物（未分配 ID，保存时 reconcile）
pub struct NewBlock {
    pub block_type: BlockType,
    pub content: Option<String>,
    pub properties: BlockProperties,
    pub indent: u32,
}

/// 块序列 → Markdown 文本
pub fn blocks_to_markdown(blocks: &[Block]) -> String {
    let mut out = String::new();
    for b in blocks {
        let content = b.content.as_deref().unwrap_or("");
        match b.block_type {
            BlockType::Heading => {
                let level = b
                    .properties
                    .get("level")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1)
                    .clamp(1, 6) as usize;
                out.push_str(&"#".repeat(level));
                out.push(' ');
                out.push_str(content);
                out.push('\n');
            }
            BlockType::ListItem => {
                out.push_str(&"  ".repeat(b.indent as usize));
                out.push_str("- ");
                out.push_str(content);
                out.push('\n');
            }
            // List 容器本身不输出（列表项表达层级）；Callout 降级为引用
            BlockType::CodeBlock => {
                let lang = b
                    .properties
                    .get("language")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                out.push_str("```");
                out.push_str(lang);
                out.push('\n');
                out.push_str(content);
                if !content.ends_with('\n') {
                    out.push('\n');
                }
                out.push_str("```\n");
            }
            BlockType::Blockquote => {
                for line in content.lines() {
                    out.push_str("> ");
                    out.push_str(line);
                    out.push('\n');
                }
            }
            BlockType::ThematicBreak => out.push_str("---\n"),
            BlockType::Callout => {
                // callout 用引用 + emoji 前缀表达
                let emoji = b
                    .properties
                    .get("emoji")
                    .and_then(|v| v.as_str())
                    .unwrap_or("💡");
                out.push_str("> ");
                out.push_str(emoji);
                out.push(' ');
                out.push_str(content);
                out.push('\n');
            }
            BlockType::List
            | BlockType::Table
            | BlockType::MathBlock
            | BlockType::Image
            | BlockType::Audio
            | BlockType::Video
            | BlockType::Iframe
            | BlockType::Embed
            | BlockType::File
            | BlockType::DocumentRef
            | BlockType::DatabaseRef => {
                out.push_str(content);
                out.push('\n');
            }
            BlockType::Paragraph => {
                out.push_str(content);
                out.push('\n');
            }
        }
    }
    out
}

/// Markdown 文本 → 块列表（类型从语法推导，ID 未分配）
pub fn markdown_to_blocks(text: &str) -> Vec<NewBlock> {
    let mut blocks = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];

        // 代码块（`` 到闭合 ``）
        if let Some(rest) = line.trim_start().strip_prefix("```") {
            let lang = rest.trim().to_string();
            let mut code = String::new();
            i += 1;
            while i < lines.len() && !lines[i].trim_start().starts_with("```") {
                code.push_str(lines[i]);
                code.push('\n');
                i += 1;
            }
            if i < lines.len() {
                i += 1; // 跳过闭合 ```
            }
            let mut props = BlockProperties::new();
            if !lang.is_empty() {
                props.insert("language".into(), lang.into());
            }
            blocks.push(NewBlock {
                block_type: BlockType::CodeBlock,
                content: Some(code.trim_end().to_string()),
                properties: props,
                indent: 0,
            });
            continue;
        }

        // 标题
        if let Some(level) = heading_level(line) {
            let content = line.trim_start()[level..].trim_start().to_string();
            let mut props = BlockProperties::new();
            props.insert("level".into(), (level as u64).into());
            blocks.push(NewBlock {
                block_type: BlockType::Heading,
                content: Some(content),
                properties: props,
                indent: 0,
            });
            i += 1;
            continue;
        }

        // 列表项（缩进 → indent）
        if let Some((indent, content)) = list_item(line) {
            blocks.push(NewBlock {
                block_type: BlockType::ListItem,
                content: Some(content.to_string()),
                properties: BlockProperties::new(),
                indent,
            });
            i += 1;
            continue;
        }

        // 引用 / callout
        if let Some(rest) = line.strip_prefix('>') {
            let rest = rest.trim_start();
            // 真正的 emoji（非 ASCII 非字母数字，如 💡）开头才当 callout；
            // ASCII 符号（* - ( 等）是 Markdown 语法，应归 blockquote，避免误吞
            if let Some(emoji) = rest
                .chars()
                .next()
                .filter(|c| !c.is_alphanumeric() && !c.is_ascii())
            {
                let mut props = BlockProperties::new();
                props.insert("emoji".into(), emoji.to_string().into());
                let content = rest
                    .chars()
                    .skip(1)
                    .collect::<String>()
                    .trim_start()
                    .to_string();
                blocks.push(NewBlock {
                    block_type: BlockType::Callout,
                    content: Some(content),
                    properties: props,
                    indent: 0,
                });
            } else {
                blocks.push(NewBlock {
                    block_type: BlockType::Blockquote,
                    content: Some(rest.to_string()),
                    properties: BlockProperties::new(),
                    indent: 0,
                });
            }
            i += 1;
            continue;
        }

        // 分隔线
        let t = line.trim();
        if t == "---" || t == "***" || t == "___" {
            blocks.push(NewBlock {
                block_type: BlockType::ThematicBreak,
                content: None,
                properties: BlockProperties::new(),
                indent: 0,
            });
            i += 1;
            continue;
        }

        // 空行：保留为空白段落块（段落分隔），保证 Markdown 往返一致
        if line.trim().is_empty() {
            blocks.push(NewBlock {
                block_type: BlockType::Paragraph,
                content: Some(String::new()),
                properties: BlockProperties::new(),
                indent: 0,
            });
            i += 1;
            continue;
        }

        // 普通段落
        blocks.push(NewBlock {
            block_type: BlockType::Paragraph,
            content: Some(line.to_string()),
            properties: BlockProperties::new(),
            indent: 0,
        });
        i += 1;
    }
    blocks
}

/// 新旧块按内容索引匹配：相同 type+content+indent 保留原块 ID（引用不破坏）。
/// 同内容的重复块按出现顺序配队，单趟 O(new+old)——此前每块对旧表全扫
/// 是 O(new×old)，且注释写着「按顺序匹配」而实现并不按序。匹配到旧块时
/// 沿用其 created/ref_id（时间与引用语义保留；此前一律重置为 now、ref_id
/// 抹成 None，引用关系每次保存都断一次）
pub fn reconcile_ids(
    old: &[Block],
    new: &[NewBlock],
    doc_id: &str,
    author: &str,
    now: &str,
) -> Vec<Block> {
    use std::collections::{HashMap, VecDeque};
    let mut index: HashMap<(BlockType, Option<&str>, u32), VecDeque<usize>> = HashMap::new();
    for (i, ob) in old.iter().enumerate() {
        index
            .entry((ob.block_type, ob.content.as_deref(), ob.indent))
            .or_default()
            .push_back(i);
    }
    let mut result = Vec::with_capacity(new.len());
    for nb in new {
        let matched = index
            .get_mut(&(nb.block_type, nb.content.as_deref(), nb.indent))
            .and_then(|q| q.pop_front());
        let (block_id, ref_id, created, modified) = match matched {
            Some(idx) => (
                old[idx].block_id.clone(),
                old[idx].ref_id.clone(),
                old[idx].created.clone(),
                old[idx].modified.clone(),
            ),
            None => (
                uuid::Uuid::now_v7().to_string(),
                None,
                now.to_string(),
                now.to_string(),
            ),
        };
        result.push(Block {
            block_id,
            block_type: nb.block_type,
            properties: nb.properties.clone(),
            content: nb.content.clone(),
            ref_id,
            indent: nb.indent,
            doc_id: doc_id.to_string(),
            created,
            modified,
            author: author.to_string(),
        });
    }
    result
}

fn heading_level(line: &str) -> Option<usize> {
    let s = line.trim_start();
    let level = s.bytes().take_while(|b| *b == b'#').count();
    if level > 0 && level <= 6 && s.as_bytes().get(level) == Some(&b' ') {
        Some(level)
    } else {
        None
    }
}

fn list_item(line: &str) -> Option<(u32, &str)> {
    let indent_chars = line.chars().take_while(|c| *c == ' ').count();
    let s = line.trim_start();
    if let Some(rest) = s.strip_prefix("- ").or_else(|| s.strip_prefix("* ")) {
        Some(((indent_chars / 2) as u32, rest))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(bt: BlockType, content: &str, indent: u32, level: u32) -> Block {
        let mut props = BlockProperties::new();
        if bt == BlockType::Heading {
            props.insert("level".into(), (level as u64).into());
        }
        Block {
            block_id: "id".into(),
            block_type: bt,
            properties: props,
            content: Some(content.to_string()),
            ref_id: None,
            indent,
            doc_id: "d1".into(),
            created: "0".into(),
            modified: "0".into(),
            author: "test".into(),
        }
    }

    #[test]
    fn blocks_to_md_roundtrip() {
        let blocks = vec![
            block(BlockType::Heading, "一级标题", 0, 1),
            block(BlockType::Paragraph, "标题下的段落", 0, 0),
            block(BlockType::ListItem, "列表项", 0, 0),
            block(BlockType::ListItem, "子项", 1, 0),
        ];
        let md = blocks_to_markdown(&blocks);
        assert_eq!(md, "# 一级标题\n标题下的段落\n- 列表项\n  - 子项\n");
    }

    #[test]
    fn markdown_to_blocks_parses_types() {
        let md = "# 标题\n段落\n- 列表\n  - 子项\n```rust\nlet x = 1;\n```\n> 引用\n---\n";
        let blocks = markdown_to_blocks(md);
        assert_eq!(blocks.len(), 7);
        assert_eq!(blocks[0].block_type, BlockType::Heading);
        assert_eq!(
            blocks[0].properties.get("level").and_then(|v| v.as_u64()),
            Some(1)
        );
        assert_eq!(blocks[1].block_type, BlockType::Paragraph);
        assert_eq!(blocks[2].block_type, BlockType::ListItem);
        assert_eq!(blocks[2].indent, 0);
        assert_eq!(blocks[3].block_type, BlockType::ListItem);
        assert_eq!(blocks[3].indent, 1);
        assert_eq!(blocks[4].block_type, BlockType::CodeBlock);
        assert_eq!(
            blocks[4]
                .properties
                .get("language")
                .and_then(|v| v.as_str()),
            Some("rust")
        );
        assert_eq!(blocks[5].block_type, BlockType::Blockquote);
        assert_eq!(blocks[6].block_type, BlockType::ThematicBreak);
    }

    #[test]
    fn roundtrip_md_to_blocks_to_md() {
        let md = "# 标题\n段落\n- 列表\n  - 子项\n```rust\nlet x = 1;\n```\n> 引用\n---\n";
        let blocks = markdown_to_blocks(md);
        let reconciled = reconcile_ids(&[], &blocks, "d1", "test", "0");
        let md2 = blocks_to_markdown(&reconciled);
        assert_eq!(md, md2, "往返应保持一致");
    }

    #[test]
    fn blockquote_markdown_prefix_not_callout() {
        // ASCII 符号前缀（** * - 等）是 Markdown 语法，归 blockquote 且不吞字符
        let blocks = markdown_to_blocks("> **粗体**\n> - 列表\n> 💡 提示\n");
        assert_eq!(blocks[0].block_type, BlockType::Blockquote);
        assert_eq!(
            blocks[0].content.as_deref(),
            Some("**粗体**"),
            "不应吞掉 ** 前缀"
        );
        assert_eq!(blocks[1].block_type, BlockType::Blockquote);
        // 真正的 emoji 前缀才当 callout
        assert_eq!(blocks[2].block_type, BlockType::Callout);
        assert_eq!(blocks[2].content.as_deref(), Some("提示"));
        // 往返一致：blockquote 不因前缀字符变成 callout
        let reconciled = reconcile_ids(&[], &blocks, "d1", "test", "0");
        let md = blocks_to_markdown(&reconciled);
        assert!(
            md.starts_with("> **粗体**\n"),
            "blockquote 原文应还原: {md}"
        );
    }

    #[test]
    fn empty_lines_roundtrip() {
        // 空行是段落分隔，必须保留（所见即所存）
        let md = "段落一\n\n段落二\n";
        let blocks = markdown_to_blocks(md);
        assert_eq!(blocks.len(), 3, "空行应保留为空白段落块");
        assert_eq!(blocks[0].content.as_deref(), Some("段落一"));
        assert_eq!(blocks[1].content.as_deref(), Some(""), "中间空行是空白块");
        let reconciled = reconcile_ids(&[], &blocks, "d1", "test", "0");
        assert_eq!(blocks_to_markdown(&reconciled), md, "空行应完整往返");
    }

    #[test]
    fn reconcile_preserves_matching_ids() {
        let old = vec![
            block(BlockType::Paragraph, "不变", 0, 0),
            block(BlockType::Paragraph, "删除", 0, 0),
        ];
        let new = markdown_to_blocks("不变\n新增\n");
        let out = reconcile_ids(&old, &new, "d1", "test", "0");
        assert_eq!(out.len(), 2);
        // "不变" 保留旧 id（第一个），"新增" 是新 id
        assert_eq!(out[0].block_id, old[0].block_id);
        assert_eq!(out[1].content.as_deref(), Some("新增"));
        assert_ne!(out[1].block_id, old[1].block_id);
    }
}
