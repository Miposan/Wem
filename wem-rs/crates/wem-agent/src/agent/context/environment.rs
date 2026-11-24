//! 环境 — 采集（git/文档/IDE）+ 初始快照 + 变化 update 注入
//!
//! 注入规则（频率 × 时效敏感性两维）：
//! - 首次组装：低频项快照进 system 静态段（缓存友好）
//! - 变化时：<environment-update> 消息注入会话流（actor=system，受控追加）
//! - 时间：不注入（current_time 工具自查）

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use wem_protocol::agent::context::UserContext;

/// git 状态缓存窗口。git status 是一次真实子进程（本仓库实测 100–200ms），
/// 而采集挡在**每次模型调用的组装路径**上——不缓存就是每步白等一两百毫秒
/// （30 步的任务白烧 3–6 秒）。几秒的窗口足够：模型看到的是「当前有哪些未
/// 提交变更」，不是即时真相源，稍旧的窗口对它的判断没有影响
const GIT_STATUS_TTL: Duration = Duration::from_secs(5);

/// 极简 TTL 缓存：键 → (采集时刻, 值)。只服务本文件的环境采集——
/// 「同一个键在窗口内只算一次」这件事在这里就够用，不额外抽象成工具
struct TtlCache<K, V> {
    ttl: Duration,
    entries: Mutex<HashMap<K, (Instant, V)>>,
}

impl<K: Eq + Hash + Clone, V: Clone> TtlCache<K, V> {
    fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// 窗口内命中就复用；否则算一次并写下。计算在**锁外**进行——采集可能跑
    /// 子进程，别让别的键（别的项目目录）等它
    fn get_or_compute(&self, key: &K, compute: impl FnOnce() -> V) -> V {
        {
            let entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((at, v)) = entries.get(key)
                && at.elapsed() < self.ttl
            {
                return v.clone();
            }
        }
        let v = compute();
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        entries.insert(key.clone(), (Instant::now(), v.clone()));
        v
    }
}

/// 进程内共享（同一项目目录被多个会话采集时只跑一次子进程）
fn git_status_cache() -> &'static TtlCache<std::path::PathBuf, (Option<String>, u32)> {
    static CACHE: OnceLock<TtlCache<std::path::PathBuf, (Option<String>, u32)>> = OnceLock::new();
    CACHE.get_or_init(|| TtlCache::new(GIT_STATUS_TTL))
}

/// 环境快照（一次组装时刻的环境状态；变化检测的对比单元）
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct EnvironmentSnapshot {
    /// 工作目录
    pub(crate) working_dir: String,
    /// git 分支（None = 非 git 目录）
    pub(crate) git_branch: Option<String>,
    /// git 未提交变更数
    pub(crate) git_dirty: u32,
    /// 权限模式（恒 bypass；高敏项——变化必须即时注入）
    pub(crate) permission_mode: &'static str,
    /// IDE 集成上下文（客户端经 update_context 传入）
    pub(crate) ide_context: Option<String>,
    /// 子 agent 占用摘要（如 `3/10（2 hibernated、1 idle 12m）`）。
    /// 由会话在名单变化时写入：空闲待任务的成员该被释放，这件事要在模型
    /// 准备再派活时自然出现在环境里，而不是靠一条打断它的通知
    pub(crate) agents: String,
}

/// 采集环境快照（git 状态 + 工作目录；IDE 部分由调用方从 UserContext 填充）
pub(crate) async fn collect_environment(
    working_dir: &std::path::Path,
    user_context: &UserContext,
    agents: String,
) -> EnvironmentSnapshot {
    // 解析在 crate::project::git_status——采集只在内核做一份，客户端展示经
    // RPC 取同一结果（不再自己跑 git）；
    // 这里只做异步包装（子进程调用不占 runtime 线程）
    let dir = working_dir.to_path_buf();
    // 走 TTL 缓存：模型调用前不再每步等一次 git 子进程
    let (git_branch, git_dirty) = tokio::task::spawn_blocking(move || {
        git_status_cache().get_or_compute(&dir, || crate::project::git_status(&dir))
    })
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

impl EnvironmentSnapshot {
    /// 初始快照段（进 system 静态尾部；仅首次组装）
    pub(crate) fn initial_section(&self) -> String {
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
        s.push_str(&format!(
            "  permission: {}（缺省放行；deny 规则与危险路径会被拦截，ask 规则会打断询问）\n",
            self.permission_mode
        ));
        if !self.agents.is_empty() {
            s.push_str(&format!("  sub agents: {}\n", self.agents));
        }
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
    pub(crate) fn update_section(&self) -> String {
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
    use std::cell::Cell;

    /// 窗口内只采一次、过期后重算、不同键各自算：环境采集（git 子进程）
    /// 每步都跑是纯延迟，缓存要在，又不能永不刷新
    #[test]
    fn ttl_cache_reuses_within_window_and_refreshes_after() {
        let calls = Cell::new(0);
        let compute = || {
            calls.set(calls.get() + 1);
            calls.get()
        };
        let cache: TtlCache<&str, u32> = TtlCache::new(Duration::from_secs(60));
        assert_eq!(cache.get_or_compute(&"a", compute), 1);
        assert_eq!(cache.get_or_compute(&"a", compute), 1, "窗口内复用");
        assert_eq!(cache.get_or_compute(&"b", compute), 2, "不同键各自算");
        assert_eq!(calls.get(), 2);

        let zero: TtlCache<&str, u32> = TtlCache::new(Duration::ZERO);
        assert_eq!(zero.get_or_compute(&"a", compute), 3);
        assert_eq!(zero.get_or_compute(&"a", compute), 4, "窗口过期后重算");
    }

    /// IDE 上下文进环境段：有值渲染、None 与空白不产生空块
    #[test]
    fn ide_context_rendered_into_section() {
        let mut env = EnvironmentSnapshot {
            working_dir: "/p".into(),
            ..Default::default()
        };
        assert!(
            !env.initial_section().contains("wem_context"),
            "无上下文时不渲染"
        );

        env.ide_context =
            Some("<wem_context source=\"ide\">active_file: a.rs</wem_context>".into());
        let s = env.initial_section();
        assert!(s.contains("<wem_context source=\"ide\">"));
        assert!(s.contains("active_file: a.rs"));

        env.ide_context = Some("   ".into());
        assert!(
            !env.initial_section().contains("wem_context"),
            "空白内容不渲染"
        );
    }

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
