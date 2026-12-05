//! read_file 的 artifact 通道：按字符范围续读本会话的落盘产物。
//!
//! 落盘产物是「工具结果太大，全文搬到盘上」的那一份。它由工具产出、只被模型
//! 顺序消费，行号视图（从第 1 行开始、按行分页）在这里不合用：一次往后的续读
//! 要按「上一趟读到哪儿」接上，而一段日志的行长度与正文字数是两回事。字符计数
//! 让每次读回多少正文可预期，也让续读位置只有一个数要说。

use std::path::Path;

use crate::agent::tools::ToolContext;
use crate::agent::tools::result::{SPILL_PREVIEW_CHARS, spill_limit_chars};

use super::lines::{FileSection, record_read};

/// 不显式传 limit 时一次读回的字符数：与落盘预览同量。模型读 artifact 是为了看
/// 预览之后的那一段，给它一个预览的量，与它本来能看到的正文相当
const DEFAULT_ARTIFACT_CHARS: usize = SPILL_PREVIEW_CHARS;

/// 按字符范围读一份 artifact：offset 是起始字符序号（1-based，缺省 1），
/// limit 是本次最多读多少字符（缺省 DEFAULT_ARTIFACT_CHARS）。返回值末尾写明
/// 读了哪一段、共多少字符、接着读传什么 offset。
pub(super) async fn read_artifact(
    ctx: &ToolContext,
    path: &Path,
    offset: Option<usize>,
    limit: Option<usize>,
) -> Result<FileSection, String> {
    let content = tokio::fs::read_to_string(path)
        .await
        .map_err(|e| format!("Failed to read {}: {}", path.display(), e))?;
    record_read(ctx, path, content.len() as u64, &content);
    let total = content.chars().count();
    let start = offset.unwrap_or(1).max(1).saturating_sub(1); // 1-based → 0-based
    if start >= total {
        return Ok(FileSection {
            text: format!("(empty range: artifact has {total} chars)\n"),
            images: Vec::new(),
        });
    }
    // 一次读的量不超过「一条结果能占的量」：再多也会在组装出口被切掉，模型拿不到，
    // 只白占一次往返。下限 1：limit=0 会让续读建议原地打转
    let window = limit
        .unwrap_or(DEFAULT_ARTIFACT_CHARS)
        .min(spill_limit_chars(ctx.env.context_max))
        .max(1);
    let start_byte = char_boundary(&content, start);
    let end_byte = char_boundary(&content, start + window);
    let end = start + content[start_byte..end_byte].chars().count();
    let mut text = String::with_capacity(end_byte - start_byte + 128);
    text.push_str(&content[start_byte..end_byte]);
    if !text.ends_with('\n') {
        text.push('\n');
    }
    if end < total {
        text.push_str(&format!(
            "(read chars {}-{} of {total}; use offset={} to continue)\n",
            start + 1,
            end,
            end + 1
        ));
    } else {
        text.push_str(&format!(
            "(read chars {}-{} of {total}; end of artifact)\n",
            start + 1,
            end
        ));
    }
    Ok(FileSection {
        text,
        images: Vec::new(),
    })
}

/// 第 n 个字符（0-based）的字节位置；越过末尾时取文件末尾
fn char_boundary(content: &str, n: usize) -> usize {
    content
        .char_indices()
        .nth(n)
        .map_or(content.len(), |(index, _)| index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests;

    /// 在会话落盘目录里造一份 artifact，返回（工作目录，上下文，路径）。
    /// 工作目录由调用方绑到变量上活到用例结尾
    fn artifact_file(body: &str) -> (tempfile::TempDir, ToolContext, std::path::PathBuf) {
        let work_dir = tempfile::tempdir().expect("系统临时目录不可用");
        let mut ctx = tests::test_ctx(work_dir.path());
        // 独占一个会话号：同一进程里别的用例也用 test_ctx（它们会清理自己的会话目录）
        crate::tests::rebind_scope(
            &mut ctx,
            format!("artifact-range-{}", uuid::Uuid::new_v4().simple()),
        );
        let tools_dir = wem_layout::session_dir(&ctx.ident.scope_id).join("tools");
        std::fs::create_dir_all(&tools_dir).unwrap();
        let path = tools_dir.join("spilled.txt");
        std::fs::write(&path, body).unwrap();
        (work_dir, ctx, path)
    }

    /// 按字符范围续读：读回的就是那一段，尾注给出总长与下一次的 offset，
    /// 多字节字符不会在范围边界上被切开
    #[tokio::test]
    async fn ranged_read_returns_the_slice_and_the_next_offset() {
        // 前 5 个字符单字节、后 5 个字符三字节：字节范围与字符范围在边界上必然不同
        let body = format!("{}{}", "a".repeat(5), "中".repeat(5));
        let (_work_dir, ctx, path) = artifact_file(&body);

        let section = read_artifact(&ctx, &path, Some(4), Some(3)).await.unwrap();

        assert_eq!(
            section.text,
            "aa中\n(read chars 4-6 of 10; use offset=7 to continue)\n"
        );
        let tail = read_artifact(&ctx, &path, Some(9), None).await.unwrap();
        assert_eq!(
            tail.text,
            "中中\n(read chars 9-10 of 10; end of artifact)\n"
        );
        let _ = std::fs::remove_dir_all(wem_layout::session_dir(&ctx.ident.scope_id));
    }

    /// 边界：offset 越过末尾报空范围（并给出实际长度）、limit=0 至少读一个字符，
    /// 免得续读建议原地打转
    #[tokio::test]
    async fn out_of_range_offset_and_zero_limit_still_guide_the_model() {
        let (_work_dir, ctx, path) = artifact_file("0123456789");

        let past_end = read_artifact(&ctx, &path, Some(11), None).await.unwrap();
        assert_eq!(past_end.text, "(empty range: artifact has 10 chars)\n");
        let zero_limit = read_artifact(&ctx, &path, Some(1), Some(0)).await.unwrap();
        assert_eq!(
            zero_limit.text,
            "0\n(read chars 1-1 of 10; use offset=2 to continue)\n"
        );
        let _ = std::fs::remove_dir_all(wem_layout::session_dir(&ctx.ident.scope_id));
    }
}
