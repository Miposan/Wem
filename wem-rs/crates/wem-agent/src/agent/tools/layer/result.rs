//! Result — 工具的结果与落点（ToolResult + Outcome + 摘要/落盘 helper）

use serde::{Deserialize, Serialize};
use wem_protocol::agent::message::ToolArtifactRef;

/// 工具结果的两种落点（02 阶段五）。
///
/// 区分它们的原因：连续失败保护只数 Fault——「模型在重复犯同一个操作错误」；
/// 命令跑了退出码非零、文件没找到这类坏消息是正常工作的一部分，模型据此
/// 换招，不该被失败保护误杀。is_error() 是给模型看的投影：Fault 与
/// Done{bad} 都标红。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// 工具没干成：参数错、内部异常——计入连续失败保护
    Fault,
    /// 被拦下：权限拒绝、不在当前可用集合、审批被拒。给模型标红，
    /// 但不计入连续失败（用户把关是正常路径，不是模型出错）
    Denied,
    /// 工具干完了，结果可能不好（命令退出码非零、文件没找到、网络失败）——不计入
    Done { bad: bool },
}

impl Outcome {
    /// 给模型看的错误标记（Fault、Denied、Done{bad} 都算）
    pub fn is_error(&self) -> bool {
        matches!(
            self,
            Outcome::Fault | Outcome::Denied | Outcome::Done { bad: true }
        )
    }
    /// 是否计入连续失败保护
    pub fn is_fault(&self) -> bool {
        matches!(self, Outcome::Fault)
    }
}

/// 工具执行结果（工具视角：文字输出 + 附带图片路径）
///
/// content 是给模型看的文字；images 是产出的图片文件路径（read_file 读图片、
/// 截图类工具）。executor 组装成协议层 ContentBlock::ToolResult 时，文字成
/// Text 子块、图片成 Image 子块。图片不走 40k 字符截断——大小防线在产出侧
/// （read_file 限 50MB）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    pub content: String,
    /// 附带图片的本地路径（空 = 纯文字结果，绝大多数工具）
    #[serde(default)]
    pub images: Vec<String>,
    /// 完整结果落盘后的引用；context 投影时转为模型可见文本。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact: Option<ToolArtifactRef>,
    pub outcome: Outcome,
}

impl ToolResult {
    /// 干成且结果好
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            images: Vec::new(),
            artifact: None,
            outcome: Outcome::Done { bad: false },
        }
    }
    /// 工具没干成（参数错、内部异常）——计入连续失败保护
    pub fn error(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            images: Vec::new(),
            artifact: None,
            outcome: Outcome::Fault,
        }
    }
    /// 被拦下（权限拒绝、不在当前可用集合、审批被拒）——标红但不计入连续失败
    pub fn denied(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            images: Vec::new(),
            artifact: None,
            outcome: Outcome::Denied,
        }
    }
    /// 干完了但结果不好（命令退出码非零、文件没找到、网络失败）——
    /// 给模型标红，但不计入连续失败保护
    pub fn soft_error(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            images: Vec::new(),
            artifact: None,
            outcome: Outcome::Done { bad: true },
        }
    }
    /// 文字 + 图片的成功结果（图片路径相对/绝对均可，投影时按绝对路径读）
    pub fn ok_with_images(content: impl Into<String>, images: Vec<String>) -> Self {
        Self {
            content: content.into(),
            images,
            artifact: None,
            outcome: Outcome::Done { bad: false },
        }
    }
    /// 给模型看的错误标记（Outcome 的投影，替代旧 is_error 字段）
    pub fn is_error(&self) -> bool {
        self.outcome.is_error()
    }

    /// 把过大的正文收缩为预览。
    ///
    /// 第一次收缩会把完整正文落盘并生成 artifact；之后再次收缩只缩短预览，
    /// 始终保留指向原始全文的 artifact，避免批级预算把单工具全文降级成
    /// “预览的预览”。
    pub(crate) async fn spill(&mut self, session_id: &str) {
        self.spill_with_preview(session_id, SPILL_PREVIEW_CHARS)
            .await;
    }

    /// 批级预算可把预览压到剩余额度以内；已有 artifact 不会被覆盖。
    pub(crate) async fn spill_with_preview(&mut self, session_id: &str, preview_chars: usize) {
        if self.artifact.is_some() {
            self.content = truncate_preview(&self.content, preview_chars);
            return;
        }

        let spilled = spill_content(session_id, &self.content, preview_chars).await;
        self.content = spilled.preview;
        self.artifact = spilled.artifact;
    }
}

impl From<wem_protocol::plugin::PluginResult> for ToolResult {
    fn from(result: wem_protocol::plugin::PluginResult) -> Self {
        use wem_protocol::plugin::PluginResultOutcome;
        let outcome = match result.outcome {
            PluginResultOutcome::Ok => Outcome::Done { bad: false },
            PluginResultOutcome::Error => Outcome::Fault,
            PluginResultOutcome::Denied => Outcome::Denied,
            PluginResultOutcome::Cancelled => Outcome::Done { bad: true },
        };
        Self {
            content: result.content,
            images: Vec::new(),
            artifact: None,
            outcome,
        }
    }
}

// ─── 摘要兜底 ──────────────────────────────────────────────

/// 内容截断摘要（无工具可问时的兜底：错误标头 + 截断正文）
pub fn plain_summary(result: &ToolResult) -> String {
    let head = if result.is_error() { "Error: " } else { "" };
    let cap = result
        .content
        .floor_char_boundary(result.content.len().min(200));
    format!("{}{}", head, &result.content[..cap])
}

// ─── 超大输出落盘（02 阶段五：会话数据目录）────────────────

/// 本会话的落盘目录：data_root/sessions/<session_id>/tools/
async fn spill_dir(session_id: &str) -> std::path::PathBuf {
    let dir = wem_protocol::paths::session_dir(session_id).join("tools");
    let _ = tokio::fs::create_dir_all(&dir).await;
    dir
}

pub(crate) const SPILL_PREVIEW_CHARS: usize = 2_000;

/// 超大输出落盘到会话数据目录，返回正文（预览 + 原始大小 + 文件路径）。
/// 落盘失败时保留完整正文并放弃 artifact，不把成功的工具调用变成错误。
struct SpilledContent {
    preview: String,
    artifact: Option<ToolArtifactRef>,
}

async fn spill_content(session_id: &str, content: &str, preview_chars: usize) -> SpilledContent {
    let dir = spill_dir(session_id).await;
    let path = dir.join(format!("{}.txt", uuid::Uuid::new_v4()));
    let original_bytes = content.len() as u64;
    let saved = tokio::fs::write(&path, content).await.is_ok();
    if !saved {
        return SpilledContent {
            preview: content.to_string(),
            artifact: None,
        };
    }
    SpilledContent {
        preview: truncate_preview(content, preview_chars),
        artifact: Some(ToolArtifactRef {
            path: path.to_string_lossy().into_owned(),
            original_bytes,
        }),
    }
}

fn truncate_preview(content: &str, max_chars: usize) -> String {
    let original_chars = content.chars().count();
    if original_chars <= max_chars {
        return content.to_string();
    }
    let hard_end = content
        .char_indices()
        .nth(max_chars)
        .map_or(content.len(), |(index, _)| index);
    let line_end = content[..hard_end]
        .rfind('\n')
        .filter(|index| content[..*index].chars().count() >= max_chars / 2);
    let cut = line_end.unwrap_or(hard_end);
    let preview_bytes = cut;
    format!(
        "{}\n\n[... truncated: original {} bytes / {} chars, preview {} bytes]",
        &content[..cut],
        content.len(),
        original_chars,
        preview_bytes
    )
}

#[cfg(test)]
mod tests {
    use super::ToolResult;
    use wem_protocol::agent::message::ToolArtifactRef;

    #[tokio::test]
    async fn spill_returns_a_structured_artifact_reference() {
        let session_id = format!("spill-test-{}", uuid::Uuid::new_v4().simple());
        let content = "0123456789".repeat(500);
        let mut result = ToolResult::ok(content.clone());

        result.spill(&session_id).await;

        let artifact = result.artifact.expect("artifact should be saved");
        assert_eq!(artifact.original_bytes, content.len() as u64);
        assert_eq!(
            tokio::fs::read_to_string(&artifact.path).await.unwrap(),
            content
        );
        assert!(result.content.contains("[... truncated"));

        let _ = tokio::fs::remove_dir_all(wem_protocol::paths::session_dir(&session_id)).await;
    }

    #[tokio::test]
    async fn repeated_spill_keeps_the_original_artifact() {
        let original = ToolArtifactRef {
            path: "original.txt".into(),
            original_bytes: 100_000,
        };
        let mut result = ToolResult::ok("x".repeat(10_000));
        result.artifact = Some(original.clone());

        result.spill("unused-session").await;

        assert_eq!(result.artifact, Some(original));
        assert!(result.content.len() < 10_000);
        assert!(result.content.contains("[... truncated"));
    }

    #[tokio::test]
    async fn spill_failure_keeps_the_full_content() {
        let content = "x".repeat(10_000);
        let mut result = ToolResult::ok(content.clone());

        result.spill("invalid\0session").await;

        assert!(result.artifact.is_none());
        assert_eq!(result.content, content);
    }

    #[test]
    fn preview_prefers_a_nearby_line_boundary() {
        let content = format!("{}\n{}", "a".repeat(1_500), "b".repeat(1_500));
        let preview = super::truncate_preview(&content, 2_000);

        assert!(preview.starts_with(&"a".repeat(1_500)));
        assert!(!preview.contains(&"b".repeat(10)));
        assert!(preview.contains("[... truncated:"));
    }
}
