//! 文件夹与 git 采集 — 本机的事实怎么取
//!
//! 这些是采集动作（跑 git、向上找仓库根），是业务对本机的约定：内核只要
//! 「文件夹是什么样」的事实（EnvironmentProbe），不认识 git、不起进程。
//! 客户端不自己跑 git——界面里没有业务，要这些信息时经 RPC 取
//!（见 daemon 的 folder.info），与环境快照同一份解析。
//!
//! 跨进程必须一致的约定（folder 规范化、数据根、配置文件名）不在这
//! 里，它们在 wem-protocol：约定只写一份，两端遵守同一份。

use std::collections::HashMap;
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use wem_agent_core::agent::context::EnvironmentProbe;

/// 从目录向上找仓库根（marker = .git，目录或文件都算——git worktree 的
/// .git 是文件；找不到返回 dir 本身）
pub fn repo_root(dir: &Path) -> PathBuf {
    let mut cur = Some(dir);
    while let Some(d) = cur {
        if d.join(".git").exists() {
            return d.to_path_buf();
        }
        cur = d.parent();
    }
    dir.to_path_buf()
}

/// 文件夹名（仓库根 basename；根为盘符根/无名时退回整段路径显示）
pub fn folder_name(dir: &Path) -> String {
    let root = repo_root(dir);
    root.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.to_string_lossy().into_owned())
}

/// git 状态快照（分支 + 未提交变更数）。非 git 目录返回 (None, 0)。
///
/// 只在这里解析一份：环境快照（喂模型）与客户端展示（经 RPC）同源，
/// 不存在「两端各跑一次 git」。
pub fn git_status(dir: &Path) -> (Option<String>, u32) {
    let out = match Command::new("git")
        .args(["status", "-b", "--porcelain"])
        .current_dir(dir)
        .output()
    {
        Ok(o) if o.status.success() => o,
        _ => return (None, 0),
    };
    let s = String::from_utf8_lossy(&out.stdout);
    let mut lines = s.lines();
    let branch = lines.next().and_then(|h| {
        h.strip_prefix("## ").map(|r| {
            let name = r.split("...").next().unwrap_or(r);
            name.split_whitespace().next().unwrap_or(name).to_string()
        })
    });
    let dirty = lines.filter(|l| !l.is_empty()).count() as u32;
    (branch, dirty)
}

/// git 状态缓存窗口。
/// git status 是一次真实子进程（本仓库实测 100–200ms），
/// 而采集挡在每次模型调用的组装路径上。
/// 不缓存就是每步白等一两百毫秒（30 步的任务白烧 3–6 秒）。
/// 几秒的窗口足够：模型看到的是「当前有哪些未提交变更」，不是即时真相源，稍旧的窗口对它的判断没有影响
const GIT_STATUS_TTL: Duration = Duration::from_secs(5);

/// 本机的环境探针：向上找 .git、跑 git、带 5 秒缓存
pub struct GitProbe;

impl EnvironmentProbe for GitProbe {
    fn repo_root(&self, dir: &Path) -> PathBuf {
        repo_root(dir)
    }

    fn folder_name(&self, dir: &Path) -> String {
        folder_name(dir)
    }

    fn git_status(&self, dir: &Path) -> (Option<String>, u32) {
        git_status_cache().get_or_compute(&dir.to_path_buf(), || git_status(dir))
    }

    /// 用户级说明书：数据根下的 AGENTS.md（本产品的布局）
    fn user_instructions(&self) -> Option<PathBuf> {
        Some(wem_layout::data_root().join("AGENTS.md"))
    }
}

/// 极简 TTL 缓存：键 → (采集时刻, 值)。只服务 git 状态的采集——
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

    /// 窗口内命中就复用；否则算一次并写下。计算在锁外进行——采集跑子进程，
    /// 别让别的键（别的文件夹目录）等它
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

/// 进程内共享（同一文件夹目录被多个会话采集时只跑一次子进程）
fn git_status_cache() -> &'static TtlCache<PathBuf, (Option<String>, u32)> {
    static CACHE: OnceLock<TtlCache<PathBuf, (Option<String>, u32)>> = OnceLock::new();
    CACHE.get_or_init(|| TtlCache::new(GIT_STATUS_TTL))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 临时目录里造 dir/sub/leaf，在 sub 放 .git，验证 leaf 向上命中 sub
    #[test]
    fn finds_root_upward() {
        let base = tempfile::tempdir().expect("系统临时目录不可用");
        let sub = base.path().join("sub");
        let leaf = sub.join("leaf").join("deep");
        std::fs::create_dir_all(&leaf).unwrap();
        std::fs::create_dir_all(sub.join(".git")).unwrap();

        assert_eq!(repo_root(&leaf), sub);
        // marker 上面的目录不被越过：base 不含 .git，从 base 出发返回 base 自身
        std::fs::remove_dir_all(sub.join(".git")).unwrap();
        assert_eq!(repo_root(&leaf), leaf);
    }

    /// worktree 的 .git 是文件，同样算 marker
    #[test]
    fn git_file_marker_counts() {
        let base = tempfile::tempdir().expect("系统临时目录不可用");
        let sub = base.path().join("wt");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join(".git"), "gitdir: ../.git/worktrees/wt\n").unwrap();
        assert_eq!(repo_root(&sub), sub);
    }

    #[test]
    fn name_is_basename() {
        let p = PathBuf::from("/a/bc/def");
        assert_eq!(folder_name(&p), "def");
    }

    /// 窗口内只采一次、过期后重算、不同键各自算：环境采集（git 子进程）
    /// 每步都跑是纯延迟，缓存要在，又不能永不刷新
    #[test]
    fn ttl_cache_reuses_within_window_and_refreshes_after() {
        let calls = std::cell::Cell::new(0);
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
}
