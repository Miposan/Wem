//! 环境 — 采集（git/文档/IDE）+ 初始快照 + 变化 update 注入
//!
//! 注入规则（docs/07-context-manager.md §四，频率 × 时效敏感性两维）：
//! - 首次组装：低频项快照进 system 静态段（缓存友好）
//! - 变化时：<environment-update> 消息注入会话流（actor=system，受控追加）
//! - 时间：不注入（current_time 工具自查）

use wem_protocol::session::UserContext;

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
        // IDE 上下文（客户端渲染好的 <wem_context source="ide"> 块，含当前文件/光标/选区）：
        // 首组装随快照进 system；之后变化走 update 注入（快照整体比较触发）
        if let Some(ide) = &self.ide_context
            && !ide.trim().is_empty()
        {
            s.push('\n');
            s.push_str(ide.trim());
            s.push('\n');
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

#[cfg(test)]
mod tests {
    use super::*;

    /// IDE 上下文进环境段：有值渲染、None 与空白不产生空块
    #[test]
    fn ide_context_rendered_into_section() {
        let mut env = EnvironmentSnapshot { working_dir: "/p".into(), ..Default::default() };
        assert!(!env.initial_section().contains("wem_context"), "无上下文时不渲染");

        env.ide_context = Some("<wem_context source=\"ide\">active_file: a.rs</wem_context>".into());
        let s = env.initial_section();
        assert!(s.contains("<wem_context source=\"ide\">"));
        assert!(s.contains("active_file: a.rs"));

        env.ide_context = Some("   ".into());
        assert!(!env.initial_section().contains("wem_context"), "空白内容不渲染");
    }

    /// 快照整体比较（diff_environment 的口径）：ide_context 变化必须触发差异
    #[test]
    fn ide_context_change_differs_snapshot() {
        let base = EnvironmentSnapshot { working_dir: "/p".into(), ..Default::default() };
        let with_ide = EnvironmentSnapshot {
            working_dir: "/p".into(),
            ide_context: Some("x".into()),
            ..Default::default()
        };
        assert_ne!(base, with_ide);
    }
}
