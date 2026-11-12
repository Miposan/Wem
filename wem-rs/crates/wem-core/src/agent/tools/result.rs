//! Result — 工具的结果与落点（ToolResult + Outcome + 摘要/落盘 helper）

use serde::{Deserialize, Serialize};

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
/// content 是给模型看的文字；images 是产出的图片文件路径（file_read 读图片、
/// 截图类工具）。executor 组装成协议层 ContentBlock::ToolResult 时，文字成
/// Text 子块、图片成 Image 子块。图片不走 40k 字符截断——大小防线在产出侧
/// （file_read 限 5MB）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    pub content: String,
    /// 附带图片的本地路径（空 = 纯文字结果，绝大多数工具）
    #[serde(default)]
    pub images: Vec<String>,
    pub outcome: Outcome,
}

impl ToolResult {
    /// 干成且结果好
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            images: Vec::new(),
            outcome: Outcome::Done { bad: false },
        }
    }
    /// 工具没干成（参数错、内部异常）——计入连续失败保护
    pub fn error(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            images: Vec::new(),
            outcome: Outcome::Fault,
        }
    }
    /// 被拦下（权限拒绝、不在当前可用集合、审批被拒）——标红但不计入连续失败
    pub fn denied(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            images: Vec::new(),
            outcome: Outcome::Denied,
        }
    }
    /// 干完了但结果不好（命令退出码非零、文件没找到、网络失败）——
    /// 给模型标红，但不计入连续失败保护
    pub fn soft_error(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            images: Vec::new(),
            outcome: Outcome::Done { bad: true },
        }
    }
    /// 文字 + 图片的成功结果（图片路径相对/绝对均可，投影时按绝对路径读）
    pub fn ok_with_images(content: impl Into<String>, images: Vec<String>) -> Self {
        Self {
            content: content.into(),
            images,
            outcome: Outcome::Done { bad: false },
        }
    }
    /// 给模型看的错误标记（Outcome 的投影，替代旧 is_error 字段）
    pub fn is_error(&self) -> bool {
        self.outcome.is_error()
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
fn spill_dir(session_id: &str) -> std::path::PathBuf {
    let dir = wem_protocol::paths::data_root()
        .join("sessions")
        .join(session_id)
        .join("tools");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// 每会话保留的落盘文件数上限（超出按修改时间淘汰最旧的）
const MAX_SPILL_FILES: usize = 100;

/// 淘汰旧落盘文件（mtime 最旧的先走）。文件名是 uuid，无法从名字排序。
fn prune_spill_files(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(std::path::PathBuf, std::time::SystemTime)> = entries
        .flatten()
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            Some((e.path(), meta.modified().ok()?))
        })
        .collect();
    if files.len() <= MAX_SPILL_FILES {
        return;
    }
    files.sort_by_key(|(_, t)| *t);
    let excess = files.len() - MAX_SPILL_FILES;
    for (path, _) in files.into_iter().take(excess) {
        let _ = std::fs::remove_file(path);
    }
}

/// 超大输出落盘到会话数据目录，返回正文（预览 + 原始大小 + 文件路径）。
/// 落盘失败退化为只截断（02：落盘失败绝不让一次成功的调用变成错误）。
pub fn spill_content(session_id: &str, content: &str, keep_chars: usize) -> String {
    let dir = spill_dir(session_id);
    let path = dir.join(format!("{}.txt", uuid::Uuid::new_v4()));
    let total = content.len();
    let saved = std::fs::write(&path, content).is_ok();
    prune_spill_files(&dir);
    let cut = content.floor_char_boundary(keep_chars);
    if saved {
        format!(
            "{}\n\n[... truncated ({} chars), full output saved to: {}]",
            &content[..cut],
            total,
            path.display()
        )
    } else {
        format!("{}\n\n[... truncated ({} chars)]", &content[..cut], total)
    }
}
