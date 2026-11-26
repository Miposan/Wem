//! read_file 的文本通道：落盘产物交给 artifact 续读，其余走行号视图
//! （分页、超长行截断、续读提示），读完记指纹。

use std::path::Path;

use wem_protocol::agent::message::ContentBlock;

use crate::agent::tools::ToolContext;
use crate::agent::tools::result::is_session_artifact;

use super::artifact::read_artifact;
use super::image::read_image;
use super::tool::{DEFAULT_MAX_LINES, MAX_LINE_CHARS};

/// 单个文件的读取产出（多文件批量时逐段拼接）
pub(super) struct FileSection {
    pub(super) text: String,
    pub(super) images: Vec<String>,
}

/// 读一个文件：文本按行号视图分页，图片走多模态通道
pub(super) async fn read_one(
    ctx: &ToolContext,
    path: &Path,
    offset: Option<usize>,
    limit: Option<usize>,
) -> Result<FileSection, String> {
    // 图片文件走多模态通道：不读文本（会 invalid utf-8 报错），返回摘要 + 图片块，
    // 多模态模型直接看图、纯文本模型至少拿到文件信息
    if ContentBlock::image_media_type(&path.to_string_lossy()).is_some() {
        let result = read_image(ctx, path).await;
        if result.is_error() {
            return Err(result.content);
        }
        return Ok(FileSection {
            text: result.content,
            images: result.images,
        });
    }
    // 落盘产物按字符范围读（见 artifact.rs）：它是工具结果里超长的那些，行号视图
    // 从第 1 行起一趟趟翻要很多次往返。图片先分派——二进制产物也存在同一个目录里
    if is_session_artifact(&ctx.ident.session_id, path) {
        return read_artifact(ctx, path, offset, limit).await;
    }
    let content = tokio::fs::read_to_string(path)
        .await
        .map_err(|e| format!("Failed to read {}: {}", path.display(), e))?;
    let lines: Vec<&str> = content.lines().collect();
    let total = lines.len();
    let start = offset.unwrap_or(1).saturating_sub(1); // 1-based → 0-based
    // 缺省分页上限：不显式传 limit 时最多读 DEFAULT_MAX_LINES 行——
    // 大文件默认全读会把上下文一次烧光（模型被迫重读时又有续读提示）
    let end = limit
        .map(|l| (start + l).min(total))
        .unwrap_or_else(|| (start + DEFAULT_MAX_LINES).min(total));
    if start >= total {
        return Ok(FileSection {
            text: format!("(empty range: file has {total} lines)\n"),
            images: Vec::new(),
        });
    }
    // 行号格式：4 位右对齐 + tab + 内容（真实行号，从 start+1 起）；
    // 超长单行截断（压缩产物一行几 MB）
    let mut out = String::new();
    for (i, line) in lines[start..end].iter().enumerate() {
        let shown: std::borrow::Cow<'_, str> = if line.chars().count() > MAX_LINE_CHARS {
            let cut = line
                .char_indices()
                .nth(MAX_LINE_CHARS)
                .map(|(idx, _)| idx)
                .unwrap_or(line.len());
            format!(
                "{}... [line truncated at {MAX_LINE_CHARS} chars]",
                &line[..cut]
            )
            .into()
        } else {
            (*line).into()
        };
        out.push_str(&format!("{:>4}\t{}\n", start + i + 1, shown));
    }
    // 没读到头写明续读方式（模型不必凭猜补读）
    if end < total {
        out.push_str(&format!(
            "(showing lines {}-{} of {}; use offset={} to continue)\n",
            start + 1,
            end,
            total,
            end + 1
        ));
    }
    // 指纹用读到的真实内容算，不是格式化后的行号视图——续读页也算「读过此文件」，
    // 后续校验比对的是整份文件
    if let Ok(meta) = tokio::fs::metadata(path).await {
        record_read(ctx, path, meta.len(), &content);
    }
    Ok(FileSection {
        text: out,
        images: Vec::new(),
    })
}

/// 读到的内容记入 file_tracker（mtime + 内容指纹），供 apply_patch 做修改检测。
/// 落盘产物的续读也走这里：读过就算读过，判据是整份文件
pub(super) fn record_read(ctx: &ToolContext, path: &Path, len: u64, content: &str) {
    ctx.resources.file_tracker.touch(
        &ctx.ident.agent_id,
        path,
        &ctx.env.working_dir,
        len,
        crate::agent::tools::file_tracker::content_hash(content.as_bytes()),
    );
}
