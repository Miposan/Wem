//! 环境 — 采集（git/文档/IDE）+ 初始快照 + 变化 update 注入
//!
//! 注入规则（docs/07-context-manager.md §四，频率 × 时效敏感性两维）：
//! - 首次组装：低频项快照进 system 静态段（缓存友好）
//! - 变化时：<environment-update> 消息注入房间流（actor=system，受控追加）
//! - 时间：不注入（current_time 工具自查）

use wem_protocol::chat_room::UserContext;

/// 环境快照（一次组装时刻的环境状态；变化检测的对比单元）
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EnvironmentSnapshot {
    /// 工作目录
    pub working_dir: String,
    /// git 分支（None = 非 git 目录）
    pub git_branch: Option<String>,
    /// git 未提交变更数
    pub git_dirty: u32,
    /// 权限模式（恒 bypass；高敏项——变化必须即时注入）
    pub permission_mode: &'static str,
    /// 用户当前打开的文档（UserContext 的文档部分）
    pub open_document: Option<String>,
    /// IDE 集成上下文（客户端经 update_context 传入）
    pub ide_context: Option<String>,
}

/// 采集环境快照（git 状态 + 工作目录；文档/IDE 部分由调用方从 UserContext 填充）
pub async fn collect_environment(working_dir: &std::path::Path, user_context: &UserContext) -> EnvironmentSnapshot {
    // 解析在 wem_protocol::project::git_status（与 TUI header 同源）；
    // 这里只做异步包装（子进程调用不占 runtime 线程）
    let dir = working_dir.to_path_buf();
    let (git_branch, git_dirty) =
        tokio::task::spawn_blocking(move || wem_protocol::project::git_status(&dir)).await.unwrap_or((None, 0));
    EnvironmentSnapshot {
        working_dir: working_dir.to_string_lossy().into_owned(),
        git_branch,
        git_dirty,
        permission_mode: "bypass",
        open_document: user_context.open_document_title.clone(),
        ide_context: user_context.ide_context.clone(),
    }
}

impl EnvironmentSnapshot {
    /// 初始快照段（进 system 静态尾部；仅首次组装）
    pub fn initial_section(&self) -> String {
        let mut s = String::from("<environment>\n");
        s.push_str(&format!("  working_dir: {}\n", self.working_dir));
        if let Some(branch) = &self.git_branch {
            let dirty = if self.git_dirty > 0 {
                format!(" ({} uncommitted)", self.git_dirty)
            } else {
                String::new()
            };
            s.push_str(&format!("  git_branch: {branch}{dirty}\n"));
        }
        s.push_str(&format!("  mode: {}（全自动执行；deny 规则与危险路径仍会被拦截）\n", self.permission_mode));
        if let Some(doc) = &self.open_document {
            s.push_str(&format!("  open_document: {doc}\n"));
        }
        s.push_str("</environment>");
        s
    }

    /// 变化更新段（进消息流；只列变化项——调用方传入旧快照做差）
    pub fn update_section(&self) -> String {
        // MVP：全量重述（项少、变化低频，差量化收益小；后续需要再精细化 diff）
        format!(
            "<environment-update>\n{}\n</environment-update>",
            self.initial_section()
                .trim_start_matches("<environment>\n")
                .trim_end_matches("</environment>")
        )
    }
}
