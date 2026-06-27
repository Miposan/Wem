//! Markdown 序列化 — block 树 ↔ Markdown 文本
//!
//! - [`render_markdown`]：扁平 blocks → Markdown（按 `parent_block_id` 组装树，深度优先输出）
//! - [`parse_markdown`]：Markdown → 扁平 blocks（行级解析，覆盖常见语法）
//!
//! 消费者：agent doc_ops（读写知识库）、未来 HTTP 导入/导出。
//!
//! 阶段1 实现：叶子块文本往返；结构属性（heading level / code language）尽力往返。
//! 复杂语法（嵌套 list、table、callout）后续按需补全 —— 当前 parse 把嵌套扁平化。

use std::collections::HashMap;

use crate::knowledge::model::{Block, BlockType};

// ─── render: blocks → markdown ───────────────────────────────

/// 把扁平 block 列表渲染为 Markdown（按 parent 组装树，深度优先）。
///
/// 顶层 parent 为 `None` 的 block 作为文档根级输出。
pub fn render_markdown(blocks: &[Block]) -> String {
    // 索引：parent_block_id → 子 block 列表（借用 blocks）
    let mut children: HashMap<Option<&str>, Vec<&Block>> = HashMap::new();
    for b in blocks {
        children.entry(b.parent_block_id.as_deref()).or_default().push(b);
    }
    let mut out = String::new();
    render_children(None, &children, &mut out);
    // 收尾：去除多余空行
    out.trim_end_matches('\n').to_string() + "\n"
}

fn render_children(
    parent: Option<&str>,
    children: &HashMap<Option<&str>, Vec<&Block>>,
    out: &mut String,
) {
    if let Some(sibs) = children.get(&parent) {
        for b in sibs {
            render_block(b, children, out);
        }
    }
}

fn render_block(b: &Block, children: &HashMap<Option<&str>, Vec<&Block>>, out: &mut String) {
    let text = b.content.as_deref().unwrap_or("");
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
            out.push_str(text);
            out.push('\n');
        }
        BlockType::Paragraph => {
            out.push_str(text);
            out.push('\n');
        }
        BlockType::CodeBlock => {
            out.push_str("```");
            if let Some(lang) = b.properties.get("language").and_then(|v| v.as_str()) {
                out.push_str(lang);
            }
            out.push('\n');
            out.push_str(text);
            out.push_str("\n```\n");
        }
        BlockType::Blockquote => {
            for line in text.lines() {
                out.push_str("> ");
                out.push_str(line);
                out.push('\n');
            }
        }
        BlockType::ListItem => {
            out.push_str("- ");
            out.push_str(text);
            out.push('\n');
        }
        BlockType::MathBlock => {
            out.push_str("$$\n");
            out.push_str(text);
            out.push_str("\n$$\n");
        }
        BlockType::ThematicBreak => out.push_str("---\n"),
        _ => {
            // 资源引用 / 其余结构块：输出 content 文本占位
            out.push_str(text);
            out.push('\n');
        }
    }
    out.push('\n');
    // 递归子块（容器块的内嵌内容）
    render_children(Some(&b.block_id), children, out);
}

// ─── parse: markdown → blocks ────────────────────────────────

/// 把 Markdown 解析为扁平 block 列表（全部挂在 `doc_id` 文档根，`parent_block_id = None`）。
///
/// 覆盖：ATX heading（#~######）、fenced code（```）、blockquote（>）、
/// unordered list（-/*）、thematic break（---/***）、paragraph（连续非空行合并）。
/// 空行仅作分隔。嵌套结构暂扁平化。
pub fn parse_markdown(md: &str, doc_id: &str) -> Vec<Block> {
    let lines: Vec<&str> = md.lines().collect();
    let now = chrono::Utc::now().to_rfc3339();
    let author = "system".to_string();
    let mut blocks = Vec::new();
    let mut i = 0;

    while i < lines.len() {
        let trimmed = lines[i].trim_start();

        // fenced code
        if let Some(rest) = trimmed.strip_prefix("```") {
            let lang = rest.trim().to_string();
            let mut code = String::new();
            i += 1;
            while i < lines.len() && !lines[i].trim_start().starts_with("```") {
                code.push_str(lines[i]);
                code.push('\n');
                i += 1;
            }
            i += 1; // 跳过闭合 ```
            blocks.push(make_block(
                doc_id,
                BlockType::CodeBlock,
                code.trim_end().to_string(),
                lang_property(&lang),
                &now,
                &author,
            ));
            continue;
        }

        // ATX heading：1~6 个 # 后必须跟空白（CommonMark），否则视作段落文本
        let hashes = trimmed.chars().take_while(|&c| c == '#').count();
        let after_hash = trimmed.chars().nth(hashes);
        let is_heading =
            (1..=6).contains(&hashes) && matches!(after_hash, Some(' ') | Some('\t') | None);
        if is_heading {
            let after: String = trimmed.chars().skip(hashes).collect();
            let text = after.trim().to_string();
            let mut props = serde_json::Map::new();
            props.insert("level".into(), (hashes as u64).into());
            blocks.push(make_block(
                doc_id,
                BlockType::Heading,
                text,
                props,
                &now,
                &author,
            ));
            i += 1;
            continue;
        }

        // thematic break
        if is_thematic_break(trimmed) {
            blocks.push(make_block(
                doc_id,
                BlockType::ThematicBreak,
                String::new(),
                serde_json::Map::new(),
                &now,
                &author,
            ));
            i += 1;
            continue;
        }

        // blockquote（连续 > 行合并）
        if trimmed.starts_with('>') {
            let mut quote = String::new();
            while i < lines.len() && lines[i].trim_start().starts_with('>') {
                let line = lines[i]
                    .trim_start()
                    .trim_start_matches('>')
                    .trim_start();
                quote.push_str(line);
                quote.push('\n');
                i += 1;
            }
            blocks.push(make_block(
                doc_id,
                BlockType::Blockquote,
                quote.trim_end().to_string(),
                serde_json::Map::new(),
                &now,
                &author,
            ));
            continue;
        }

        // unordered list item
        if let Some(rest) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")) {
            blocks.push(make_block(
                doc_id,
                BlockType::ListItem,
                rest.to_string(),
                serde_json::Map::new(),
                &now,
                &author,
            ));
            i += 1;
            continue;
        }

        // 空行
        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // paragraph（合并连续非结构行）
        let mut para = String::new();
        while i < lines.len() {
            let t = lines[i].trim_start();
            if t.is_empty()
                || t.starts_with('#')
                || t.starts_with("```")
                || t.starts_with('>')
                || t.starts_with("- ")
                || t.starts_with("* ")
                || is_thematic_break(t)
            {
                break;
            }
            if !para.is_empty() {
                para.push('\n');
            }
            para.push_str(t.trim());
            i += 1;
        }
        if !para.is_empty() {
            blocks.push(make_block(
                doc_id,
                BlockType::Paragraph,
                para,
                serde_json::Map::new(),
                &now,
                &author,
            ));
        }
    }
    blocks
}

fn is_thematic_break(s: &str) -> bool {
    let stripped: String = s.chars().filter(|&c| !c.is_whitespace()).collect();
    matches!(stripped.as_str(), "---" | "***" | "___")
}

fn lang_property(lang: &str) -> serde_json::Map<String, serde_json::Value> {
    let mut p = serde_json::Map::new();
    if !lang.is_empty() {
        p.insert("language".into(), lang.into());
    }
    p
}

fn make_block(
    doc_id: &str,
    block_type: BlockType,
    content: String,
    properties: serde_json::Map<String, serde_json::Value>,
    now: &str,
    author: &str,
) -> Block {
    Block {
        block_id: uuid::Uuid::new_v4().to_string(),
        block_type,
        properties,
        content: Some(content),
        ref_id: None,
        parent_block_id: None,
        doc_id: doc_id.to_string(),
        created: now.to_string(),
        modified: now.to_string(),
        author: author.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_then_render_roundtrip_paragraphs() {
        let md = "# 标题\n\n第一段。\n\n第二段。\n";
        let blocks = parse_markdown(md, "doc1");
        // 标题 + 2 段落
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0].block_type, BlockType::Heading);
        assert_eq!(
            blocks[0].properties.get("level").and_then(|v| v.as_u64()),
            Some(1)
        );
        assert_eq!(blocks[1].block_type, BlockType::Paragraph);

        let rendered = render_markdown(&blocks);
        assert!(rendered.contains("# 标题"));
        assert!(rendered.contains("第一段。"));
        assert!(rendered.contains("第二段。"));
    }

    #[test]
    fn parse_code_block_with_language() {
        let md = "```rust\nfn main() {}\n```\n";
        let blocks = parse_markdown(md, "doc1");
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].block_type, BlockType::CodeBlock);
        assert_eq!(
            blocks[0].properties.get("language").and_then(|v| v.as_str()),
            Some("rust")
        );
        assert_eq!(blocks[0].content.as_deref(), Some("fn main() {}"));

        let rendered = render_markdown(&blocks);
        assert!(rendered.contains("```rust"));
        assert!(rendered.contains("fn main() {}"));
    }

    #[test]
    fn parse_list_and_quote() {
        let md = "- 项目一\n- 项目二\n\n> 引用\n> 第二行\n";
        let blocks = parse_markdown(md, "doc1");
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0].block_type, BlockType::ListItem);
        assert_eq!(blocks[1].block_type, BlockType::ListItem);
        assert_eq!(blocks[2].block_type, BlockType::Blockquote);
        assert!(blocks[2].content.as_deref().unwrap_or("").contains("引用"));
    }

    #[test]
    fn render_nested_via_parent() {
        // 构造一个 heading + 其子段落，验证 parent 组装
        let now = "2026-06-27T00:00:00Z";
        let h = Block {
            block_id: "h1".into(),
            block_type: BlockType::Heading,
            properties: {
                let mut m = serde_json::Map::new();
                m.insert("level".into(), 2u64.into());
                m
            },
            content: Some("二级".into()),
            ref_id: None,
            parent_block_id: None,
            doc_id: "d".into(),
            created: now.into(),
            modified: now.into(),
            author: "a".into(),
        };
        let p = Block {
            block_id: "p1".into(),
            block_type: BlockType::Paragraph,
            properties: serde_json::Map::new(),
            content: Some("子段落".into()),
            ref_id: None,
            parent_block_id: Some("h1".into()),
            doc_id: "d".into(),
            created: now.into(),
            modified: now.into(),
            author: "a".into(),
        };
        let rendered = render_markdown(&[h, p]);
        let h_pos = rendered.find("## 二级").unwrap();
        let p_pos = rendered.find("子段落").unwrap();
        assert!(h_pos < p_pos, "heading 应在子段落之前");
    }
}
