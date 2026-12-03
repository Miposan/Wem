//! 补丁文本模型与解析：纯函数、零 I/O。
//!
//! 格式：
//! ```text
//! *** Begin Patch
//! *** Update File: src/main.rs
//!  fn main() {
//! -    println!("hello");
//! +    println!("world");
//!  }
//! *** Add File: src/new.rs
//! fn new_fn() {}
//! *** Delete File: src/old.rs
//! *** End Patch
//! ```

// ─── 数据模型 ──────────────────────────────────────────────────

#[derive(Debug)]
pub(super) enum FileOp {
    Update { path: String, hunks: Vec<Hunk> },
    Add { path: String, content: String },
    Delete { path: String },
}

/// 一个 hunk：在文件中找到 old_text，替换为 new_text。
/// old_text 和 new_text 都包含上下文行（用于精确定位 + 唯一性）。
#[derive(Debug)]
pub(super) struct Hunk {
    pub(super) old_text: String,
    pub(super) new_text: String,
}

// ─── Patch 解析器 ─────────────────────────────────────────────

pub(super) fn parse_patch(patch: &str) -> Result<Vec<FileOp>, String> {
    let lines: Vec<&str> = patch.lines().collect();
    let mut ops = Vec::new();
    let mut i = 0;

    // 跳过 *** Begin Patch
    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed == "*** Begin Patch" {
            i += 1;
            break;
        }
        if trimmed.starts_with("*** Update File:")
            || trimmed.starts_with("*** Add File:")
            || trimmed.starts_with("*** Delete File:")
        {
            break; // 没有 Begin Patch 头也允许
        }
        if !trimmed.is_empty() {
            break;
        }
        i += 1;
    }

    while i < lines.len() {
        let line = lines[i];

        if line.trim_start().starts_with("*** End Patch") || line.trim_start() == "*** End" {
            break;
        }

        if let Some(path) = parse_header(line, "*** Update File:") {
            let (hunks, next) = parse_update_hunks(&lines, i + 1);
            if hunks.is_empty() {
                return Err(format!("Update File {} has no hunks", path));
            }
            ops.push(FileOp::Update { path, hunks });
            i = next;
        } else if let Some(path) = parse_header(line, "*** Add File:") {
            let (content, next) = parse_add_content(&lines, i + 1);
            ops.push(FileOp::Add { path, content });
            i = next;
        } else if let Some(path) = parse_header(line, "*** Delete File:") {
            ops.push(FileOp::Delete { path });
            i += 1;
        } else if line.trim().is_empty() {
            i += 1;
        } else {
            // 认不出就报错，不要跳过：跳过会让后面的 hunk 错位，报出来的错
            // 指向错误的位置，模型按错误诊断去改，永远改不好
            return Err(format!(
                "第 {} 行无法识别：{line:?}。结构行要顶格写（*** Update File: / *** Add File: / *** Delete File: / *** End Patch），其余行以空格、- 或 + 开头",
                i + 1
            ));
        }
    }

    if ops.is_empty() {
        return Err("Patch contains no file operations".to_string());
    }
    Ok(ops)
}

/// 从 *** Header: path 行提取 path
fn parse_header(line: &str, header: &str) -> Option<String> {
    let trimmed = line.trim_start();
    trimmed
        .strip_prefix(header)
        .map(|rest| rest.trim().to_string())
}

/// patch 涉及的目标文件清单（按出现序去重）。只认文件操作头、不校验
/// hunks——压缩摘要用它提取「动过哪些文件」这一既成事实，patch 是否
/// 合法可执行与事实记录无关
pub(crate) fn patch_targets(patch: &str) -> Vec<String> {
    const HEADERS: [&str; 3] = ["*** Update File:", "*** Add File:", "*** Delete File:"];
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for line in patch.lines() {
        let Some(path) = HEADERS.into_iter().find_map(|h| parse_header(line, h)) else {
            continue;
        };
        if seen.insert(path.clone()) {
            out.push(path);
        }
    }
    out
}

/// 解析 Update File 的 hunks，返回 (hunks, next_line_index)
fn parse_update_hunks(lines: &[&str], start: usize) -> (Vec<Hunk>, usize) {
    let mut hunks = Vec::new();
    let mut i = start;
    let mut current_old: Vec<String> = Vec::new();
    let mut current_new: Vec<String> = Vec::new();

    // 原始行序遍历：context → 两个列表都加；- → 只加 old；+ → 只加 new
    while i < lines.len() {
        let line = lines[i];
        // 结构行去掉行首空白再判：格式规定顶格写，但粘贴进对话时常被缩进，
        // 顶层解析、hunk 内容、Add 内容三处必须是同一套判法
        let marker = line.trim_start();

        // 遇到下一个文件操作头或 End Patch → 结束
        if marker.starts_with("*** Update File:")
            || marker.starts_with("*** Add File:")
            || marker.starts_with("*** Delete File:")
            || marker.starts_with("*** End Patch")
            || marker.starts_with("*** End")
        {
            break;
        }

        // @@ 分隔符：当前 hunk 结束，开始新 hunk。只认顶格：顶格带上下文
        // （@@ 后面跟文字）是同一种写法；缩进的 @@ 是正文——context 行以空格
        // 开头，" @@ foo" 表示正文里有一行 "@@ foo"，认成分隔符会毁掉含 @@
        // 的代码的补丁
        if line == "@@" || line.starts_with("@@ ") {
            if !current_old.is_empty() || !current_new.is_empty() {
                hunks.push(Hunk {
                    old_text: current_old.join("\n"),
                    new_text: current_new.join("\n"),
                });
                current_old.clear();
                current_new.clear();
            }
            i += 1;
            continue;
        }

        if let Some(content) = line.strip_prefix('-') {
            current_old.push(content.to_string());
        } else if let Some(content) = line.strip_prefix('+') {
            current_new.push(content.to_string());
        } else {
            // context 行：strip 一个前导空格（diff 格式约定）
            let content = line.strip_prefix(' ').unwrap_or(line);
            current_old.push(content.to_string());
            current_new.push(content.to_string());
        }
        i += 1;
    }

    // 最后一个 hunk
    if !current_old.is_empty() || !current_new.is_empty() {
        hunks.push(Hunk {
            old_text: current_old.join("\n"),
            new_text: current_new.join("\n"),
        });
    }

    (hunks, i)
}

/// 解析 Add File 的内容，返回 (content, next_line_index)
fn parse_add_content(lines: &[&str], start: usize) -> (String, usize) {
    let mut content_lines = Vec::new();
    let mut i = start;

    while i < lines.len() {
        let line = lines[i];
        let marker = line.trim_start();
        if marker.starts_with("*** Update File:")
            || marker.starts_with("*** Add File:")
            || marker.starts_with("*** Delete File:")
            || marker.starts_with("*** End Patch")
            || marker.starts_with("*** End")
        {
            break;
        }
        // 剥前导 '+'（codex 语法要求每行带 +；无 + 的写法也接受）
        content_lines.push(line.strip_prefix('+').unwrap_or(line).to_string());
        i += 1;
    }

    // 去掉尾部空行
    while matches!(content_lines.last(), Some(l) if l.is_empty()) {
        content_lines.pop();
    }

    (content_lines.join("\n"), i)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_basic_update() {
        let patch = "*** Begin Patch\n\
*** Update File: src/main.rs\n\
 fn main() {\n\
-    println!(\"hello\");\n\
+    println!(\"world\");\n\
 }\n\
*** End Patch";
        let ops = parse_patch(patch).unwrap();
        assert_eq!(ops.len(), 1);
        match &ops[0] {
            FileOp::Update { path, hunks } => {
                assert_eq!(path, "src/main.rs");
                assert_eq!(hunks.len(), 1);
                assert!(hunks[0].old_text.contains("println!(\"hello\")"));
                assert!(hunks[0].new_text.contains("println!(\"world\")"));
                // 上下文行应在 old 和 new 中都存在
                assert!(hunks[0].old_text.contains("fn main() {"));
                assert!(hunks[0].new_text.contains("fn main() {"));
            }
            other => panic!("expected Update, got {:?}", other),
        }
    }

    #[test]
    fn parse_multiple_hunks() {
        let patch = "*** Begin Patch\n\
*** Update File: src/lib.rs\n\
 fn a() {\n\
-old;\n\
+new;\n\
}\n\
@@\n\
 fn b() {\n\
-old2;\n\
+new2;\n\
}\n\
*** End Patch";
        let ops = parse_patch(patch).unwrap();
        assert_eq!(ops.len(), 1);
        match &ops[0] {
            FileOp::Update { hunks, .. } => {
                assert_eq!(hunks.len(), 2, "should have 2 hunks separated by @@");
                assert!(hunks[0].old_text.contains("old;"));
                assert!(hunks[1].old_text.contains("old2;"));
            }
            other => panic!("expected Update, got {:?}", other),
        }
    }

    #[test]
    fn parse_add_file() {
        let patch = "*** Begin Patch\n\
*** Add File: new.txt\n\
hello world\n\
line 2\n\
*** End Patch";
        let ops = parse_patch(patch).unwrap();
        assert_eq!(ops.len(), 1);
        match &ops[0] {
            FileOp::Add { path, content } => {
                assert_eq!(path, "new.txt");
                assert_eq!(content, "hello world\nline 2");
            }
            other => panic!("expected Add, got {:?}", other),
        }
    }

    #[test]
    fn parse_delete_file() {
        let patch = "*** Begin Patch\n\
*** Delete File: old.txt\n\
*** End Patch";
        let ops = parse_patch(patch).unwrap();
        assert_eq!(ops.len(), 1);
        match &ops[0] {
            FileOp::Delete { path } => assert_eq!(path, "old.txt"),
            other => panic!("expected Delete, got {:?}", other),
        }
    }

    #[test]
    fn parse_multi_file_patch() {
        let patch = "*** Begin Patch\n\
*** Update File: a.rs\n\
-x\n\
+y\n\
*** Add File: b.rs\n\
new content\n\
*** Delete File: c.rs\n\
*** End Patch";
        let ops = parse_patch(patch).unwrap();
        assert_eq!(ops.len(), 3);
        assert!(matches!(&ops[0], FileOp::Update { path, .. } if path == "a.rs"));
        assert!(matches!(&ops[1], FileOp::Add { path, .. } if path == "b.rs"));
        assert!(matches!(&ops[2], FileOp::Delete { path } if path == "c.rs"));
    }

    #[test]
    fn parse_pure_addition() {
        // 只有 + 行（纯新增，无删除）
        let patch = "*** Begin Patch\n\
*** Update File: src/main.rs\n\
 fn main() {\n\
+    // new comment\n\
 }\n\
*** End Patch";
        let ops = parse_patch(patch).unwrap();
        match &ops[0] {
            FileOp::Update { hunks, .. } => {
                // old_text 只有上下文行（无 - 行）
                assert!(hunks[0].old_text.contains("fn main() {"));
                assert!(!hunks[0].old_text.contains("// new comment"));
                // new_text 包含新增行
                assert!(hunks[0].new_text.contains("// new comment"));
            }
            other => panic!("expected Update, got {:?}", other),
        }
    }

    #[test]
    fn parse_pure_removal() {
        // 只有 - 行（纯删除，无新增）
        let patch = "*** Begin Patch\n\
*** Update File: src/main.rs\n\
 fn main() {\n\
-    // stale comment\n\
 }\n\
*** End Patch";
        let ops = parse_patch(patch).unwrap();
        match &ops[0] {
            FileOp::Update { hunks, .. } => {
                assert!(hunks[0].old_text.contains("// stale comment"));
                assert!(!hunks[0].new_text.contains("// stale comment"));
            }
            other => panic!("expected Update, got {:?}", other),
        }
    }

    #[test]
    fn indented_structural_marker_ends_content_consistently() {
        // 结构行一律去掉行首空白再判：缩进的文件头是下一个文件的开头，
        // 不能因为缩进就被当成上一个文件的内容吞掉
        let patch = "*** Begin Patch\n\
  *** Add File: a.md\n\
  first\n\
  *** Add File: b.md\n\
  second\n\
  *** End Patch";
        let ops = parse_patch(patch).unwrap();
        assert_eq!(ops.len(), 2, "缩进的文件头要拆成两个操作");
        match (&ops[0], &ops[1]) {
            (
                FileOp::Add {
                    path: first_path,
                    content: first_content,
                },
                FileOp::Add {
                    path: second_path,
                    content: second_content,
                },
            ) => {
                assert_eq!(first_path, "a.md");
                assert_eq!(second_path, "b.md");
                assert_eq!(first_content.trim(), "first");
                assert_eq!(second_content.trim(), "second");
            }
            other => panic!("expected two Adds, got {:?}", other),
        }
    }

    #[test]
    fn parse_content_with_stars() {
        // 文件内容包含 *** 开头的行——不应被误认为 header（code review #3/#4 修复验证）
        let patch = "*** Begin Patch\n\
*** Add File: notes.md\n\
*** This is content\n\
*** not a header\n\
real content\n\
*** End Patch";
        let ops = parse_patch(patch).unwrap();
        match &ops[0] {
            FileOp::Add { content, .. } => {
                assert!(
                    content.contains("*** This is content"),
                    "content should retain *** lines"
                );
                assert!(content.contains("*** not a header"));
                assert!(content.contains("real content"));
            }
            other => panic!("expected Add, got {:?}", other),
        }
    }

    #[test]
    fn top_level_at_at_with_context_still_separates_hunks() {
        // 顶格 @@ 后面跟上下文文字是合法写法（粘贴进对话时常见），仍要认成分隔符
        let patch = "*** Begin Patch
*** Update File: test.rs
 context a
- old a
+ new a
@@ context b
 context b
- old b
+ new b
*** End Patch";
        let ops = parse_patch(patch).unwrap();
        match &ops[0] {
            FileOp::Update { hunks, .. } => assert_eq!(hunks.len(), 2),
            other => panic!("应为 Update：{other:?}"),
        }
    }

    #[test]
    fn unrecognized_line_reports_its_number_instead_of_being_skipped() {
        // 认不出就跳过会让错误指向错误的位置，模型按错误诊断去改，永远改不好
        let patch = "*** Begin Patch
garbage
*** End Patch";
        let error = parse_patch(patch).unwrap_err();
        assert!(error.contains("第 2 行"), "应指明行号：{error}");
        assert!(error.contains("garbage"), "应带上原文：{error}");
    }

    fn parse_content_with_at_at() {
        // 文件内容包含 @@ —— context 行 " @@" 不应被误认为 hunk 分隔符
        let patch = "*** Begin Patch
*** Update File: test.rs
 line1
- old
+ new
 @@
 line3
*** End Patch";
        let ops = parse_patch(patch).unwrap();
        match &ops[0] {
            FileOp::Update { hunks, .. } => {
                assert_eq!(hunks.len(), 1, "' @@' is context, not separator");
                assert!(hunks[0].old_text.contains("@@"));
            }
            other => panic!("expected Update, got {:?}", other),
        }
    }

    #[test]
    fn parse_empty_patch_errors() {
        assert!(parse_patch("*** Begin Patch\n*** End Patch").is_err());
    }

    /// 目标清单只认文件操作头：三种头都收、按出现序去重、正文里的
    /// *** 行不误判、非法 patch（无 hunks）照样能提出事实
    #[test]
    fn patch_targets_lists_file_headers_only() {
        let patch = "*** Begin Patch\n\
*** Update File: a.rs\n\
 -old\n\
 +new\n\
*** Add File: b.rs\n\
content\n\
*** Delete File: a.rs\n\
*** End Patch";
        assert_eq!(
            patch_targets(patch),
            vec!["a.rs", "b.rs"],
            "同文件去重且保序"
        );

        // 缺 Begin/End 头、Update 无 hunks（执行会拒绝）——事实提取不受影响
        assert_eq!(
            patch_targets("*** Update File: c.rs"),
            vec!["c.rs"],
            "不校验可执行性"
        );
        assert!(patch_targets("plain text\nno headers").is_empty());
    }

    #[test]
    fn parse_no_begin_header_ok() {
        // 没有 *** Begin Patch 头也应该能解析
        let patch = "*** Update File: a.rs\n\
-x\n\
+y";
        let ops = parse_patch(patch).unwrap();
        assert_eq!(ops.len(), 1);
    }

    #[test]
    fn parse_context_line_strips_one_workspace() {
        // context 行前导空格是格式约定，应被 strip 一个
        let patch = "*** Begin Patch
*** Update File: a.rs
     indented_code();
-old;
+new;
*** End Patch";
        let ops = parse_patch(patch).unwrap();
        match &ops[0] {
            FileOp::Update { hunks, .. } => {
                assert!(
                    hunks[0].old_text.contains("    indented_code();"),
                    "context should have 4-workspace indent after stripping format prefix, got: {}",
                    hunks[0].old_text
                );
            }
            other => panic!("expected Update, got {:?}", other),
        }
    }
}
