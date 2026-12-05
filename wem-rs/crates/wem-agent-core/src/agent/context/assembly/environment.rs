//! 环境 — 采集（git/文档/IDE）+ 初始快照 + 变化 update 注入
//!
//! 注入规则（频率 × 时效敏感性两维）：
//! - 首次组装：低频项快照进 system 静态段（缓存友好）
//! - 变化时：<environment-update> 消息注入会话流（actor=system，受控追加）
//! - 时间：不注入（current_time 工具自查）

use super::probe::EnvironmentProbe;
use crate::agent::context::UserContext;

/// 环境快照（一次组装时刻的环境状态；变化检测的对比单元）
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EnvironmentSnapshot {
    pub working_dir: String,
    /// git 分支（None = 非 git 目录）
    pub git_branch: Option<String>,
    /// git 未提交变更数
    pub git_dirty: u32,
    /// 权限模式（恒 bypass；高敏项——变化必须即时注入）
    pub permission_mode: &'static str,
    /// IDE 集成上下文（客户端经 update_context 传入）
    pub ide_context: Option<String>,
    /// 子 agent 占用摘要（如 3/10（2 hibernated、1 idle 12m））。
    /// 由会话在名单变化时写入：空闲待任务的成员该被释放，这件事要在模型
    /// 准备再派活时自然出现在环境里，而不是靠一条打断它的通知
    pub agents: String,
}

/// 采集环境快照（git 状态 + 工作目录；IDE 部分由调用方从 UserContext 填充）
pub(crate) async fn collect_environment(
    probe: &std::sync::Arc<dyn EnvironmentProbe>,
    working_dir: &std::path::Path,
    user_context: &UserContext,
    agents: String,
) -> EnvironmentSnapshot {
    // 采集与缓存策略都在探针实现里（业务）；这里只做异步包装
    //（探针可能跑子进程，不占 runtime 线程）
    let dir = working_dir.to_path_buf();
    let probe = probe.clone();
    let (git_branch, git_dirty) = tokio::task::spawn_blocking(move || probe.git_status(&dir))
        .await
        .unwrap_or((None, 0));
    EnvironmentSnapshot {
        working_dir: working_dir.to_string_lossy().into_owned(),
        git_branch,
        git_dirty,
        permission_mode: "bypass",

        ide_context: user_context.ide_context.clone(),
        agents,
    }
}

// 环境块的措辞（初始段 / 变化段）在 PromptText 实现：快照只有事实，渲染归文案

#[cfg(test)]
mod tests {
    use super::*;

    /// 快照整体比较（diff_environment 的口径）：ide_context 变化必须触发差异
    #[test]
    fn ide_context_change_differs_snapshot() {
        let base = EnvironmentSnapshot {
            working_dir: "/p".into(),
            ..Default::default()
        };
        let with_ide = EnvironmentSnapshot {
            working_dir: "/p".into(),
            ide_context: Some("x".into()),
            ..Default::default()
        };
        assert_ne!(base, with_ide);
    }
}
