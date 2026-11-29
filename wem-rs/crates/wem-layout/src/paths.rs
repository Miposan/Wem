//! 路径策略 — 统一决定配置和数据文件放哪里
//!
//! daemon 在整台电脑上只跑一个，但可能被 TUI 启动、被桌面端启动、也可能
//! 手动启动，每次的启动目录都可能不同。
//!
//! 开发 / 生产两套位置（is_dev 判定）：
//! - 开发模式（debug 编译，或设了 WEM_ENV=dev）：全部收在仓库根的
//!   .wem_develop/ 下（wem.json、wem.db、日志）——删掉整个文件夹即清空
//!   开发数据，不碰个人数据
//! - 生产模式（release 编译的安装版，或设了 WEM_ENV=prod）：数据放 ~/.wem/
//!   （全机一份）；配置先看当前目录有没有 wem.json（文件夹自己的配置优先），
//!   没有再用 ~/.wem/wem.json。~ 指用户主目录（Windows 是
//!   C:\Users\<用户名>\.wem\，代码里读 USERPROFILE）
//!
//! 环境变量（测试 / 特殊安装）：
//! - WEM_ENV：显式指定 dev / prod，盖过编译类型判定
//! - WEM_DATA_ROOT：数据根目录整个搬家（优先级最高）
//! - WEM_CONFIG：直接指定配置文件，跳过下面的查找

use std::path::{Path, PathBuf};

/// 配置文件名（各级查找共用）
pub const CONFIG_FILE_NAME: &str = "wem.json";

/// 开发 / 生产模式判定：WEM_ENV 显式指定优先；没设时看编译类型——
/// debug 编译（cargo run / cargo test / 桌面端开发模式跑的 target/debug exe）
/// 是开发模式，release（安装版）是生产模式
pub fn is_dev() -> bool {
    match std::env::var("WEM_ENV").as_deref() {
        Ok("dev") => true,
        Ok("prod") => false,
        _ => cfg!(debug_assertions),
    }
}

/// 数据根目录：WEM_DATA_ROOT 显式搬家 > 按模式（dev = 文件夹 .wem_develop/，
/// prod = ~/.wem/）。首次访问创建目录。
pub fn data_root() -> PathBuf {
    if let Ok(p) = std::env::var("WEM_DATA_ROOT")
        && !p.is_empty()
    {
        let p = PathBuf::from(p);
        let _ = std::fs::create_dir_all(&p);
        return p;
    }
    if is_dev() {
        return dev_data_root();
    }
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::current_dir().unwrap_or_default());
    let root = home.join(".wem");
    let _ = std::fs::create_dir_all(&root);
    root
}

/// 开发模式的数据根：可执行文件所属文件夹（从 exe 往上找含 .git 的目录，
/// 即 git 仓库根）下的 .wem_develop/。不管从哪个目录启动（TUI 拉起 /
/// 手动跑 / 桌面端开发模式），exe 都编译自同一个仓库，所以数据始终落在
/// 文件夹的同一处；找不到 .git（exe 被拷走）就退回启动目录。
fn dev_data_root() -> PathBuf {
    let exe = std::env::current_exe().ok();
    let dir = dev_data_root_from(exe.as_deref());
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// dev_data_root 的纯计算部分：给定可执行文件路径算出它该用哪个数据根，
/// 不碰文件系统。单独拎出来是为了能在临时目录搭的假仓库上验查找链——
/// 直接测 dev_data_root 会去找本仓库旁边那个真实数据根。
fn dev_data_root_from(exe: Option<&Path>) -> PathBuf {
    let folder = exe
        .and_then(|exe| {
            exe.ancestors()
                .skip(1)
                // .git 是普通仓库是目录、worktree 是文件，两种都认
                .find(|d| d.join(".git").exists())
                .map(|d| d.to_path_buf())
        })
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
    folder.join(".wem_develop")
}

/// 日志目录（data_root/logs）
pub fn log_dir() -> PathBuf {
    data_root().join("logs")
}

/// 默认 DB 路径（data_root/wem.db；wem.json 的 database.path 或 WEM_DB_PATH 可覆盖）
pub fn default_db_path() -> PathBuf {
    data_root().join("wem.db")
}

/// 全部 Session 的数据根目录。
pub fn sessions_root() -> PathBuf {
    data_root().join("sessions")
}

/// 单个 Session 的数据目录。
pub fn session_dir(session_id: &str) -> PathBuf {
    sessions_root().join(session_id)
}

/// 生产目录骨架：首次运行把东西该在的地方一次建好，用户「文件都在哪」有答案。
///
/// 布局（data_root 之下）：
/// - wem.json 配置；wem.db 数据库；logs/ 日志；sessions/ 会话附件与快照；
/// - models/asr/ 本地语音模型（用户手动放置，见 audio/local.rs 的约定）。
pub fn ensure_layout() -> PathBuf {
    let root = data_root();
    let _ = std::fs::create_dir_all(sessions_root());
    let _ = std::fs::create_dir_all(log_dir());
    let _ = std::fs::create_dir_all(root.join("models").join("asr"));
    root
}

/// 找配置文件的位置：
/// 1. 设了 WEM_CONFIG 环境变量 → 直接用它
/// 2. 开发模式 → .wem_develop/wem.json（开发配置和数据放一起）
/// 3. 生产模式：当前目录有 wem.json 就用它（文件夹自己的配置优先），
///    没有再用 ~/.wem/wem.json（个人默认配置）
pub fn config_path() -> PathBuf {
    if let Ok(p) = std::env::var("WEM_CONFIG")
        && !p.is_empty()
    {
        return PathBuf::from(p);
    }
    if is_dev() {
        return data_root().join(CONFIG_FILE_NAME);
    }
    let local = Path::new(CONFIG_FILE_NAME);
    if local.exists() {
        return local.to_path_buf();
    }
    data_root().join(CONFIG_FILE_NAME)
}

// ─── wem 的家目录 ─────────────────────────────────────────────

/// wem 全局配置目录（~/.wem；多端一致的 USERPROFILE/HOME 解析）
pub fn wem_home() -> PathBuf {
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map(PathBuf::from)
        .unwrap_or_default();
    home.join(".wem")
}

/// 全局助手的默认工作区（~/.wem/workspace；相对路径的草稿/临时产物落点，
/// 绝对路径仍可自由触达任意位置——工具层无目录硬限制）
pub fn assistant_working_dir() -> PathBuf {
    wem_home().join("workspace")
}

// Tests

#[cfg(test)]
mod tests {
    use super::*;

    /// 环境变量是进程级的，而 cargo 默认并行跑测试——下面几个用例操作
    /// 同一批变量（WEM_CONFIG / WEM_ENV / WEM_DATA_ROOT / USERPROFILE），并行
    /// 会互相打乱断言（一个刚 set、另一个就清掉）。用一把进程内锁把它们串行化
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn lock_env() -> std::sync::MutexGuard<'static, ()> {
        ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 查找链：WEM_CONFIG 显式指定直接命中（其余分支在 data_root_* 用例
    /// 一并覆盖）
    #[test]
    fn config_path_respects_env_override() {
        let _guard = lock_env();
        // SAFETY: ENV_LOCK 保证与同类测试串行，进程内独占修改
        unsafe { std::env::set_var("WEM_CONFIG", "/tmp/zz-wem.json") };
        assert_eq!(config_path(), PathBuf::from("/tmp/zz-wem.json"));
        unsafe { std::env::remove_var("WEM_CONFIG") };
    }

    /// 开发数据根就是 exe 往上第一个含 .git 的目录下的 .wem_develop/。
    /// 用临时目录搭一棵假的仓库树来验查找链：断言真实数据根长在哪，就会去
    /// 碰本仓库旁边那个 .wem_develop
    #[test]
    fn dev_data_root_sits_below_the_git_root() {
        let repo = tempfile::tempdir().expect("系统临时目录不可用");
        std::fs::create_dir(repo.path().join(".git")).expect(".git 可建");
        let exe = repo
            .path()
            .join("target")
            .join("debug")
            .join("deps")
            .join("wem.exe");
        std::fs::create_dir_all(exe.parent().expect("exe 有父目录")).expect("目录可建");

        assert_eq!(
            dev_data_root_from(Some(&exe)),
            repo.path().join(".wem_develop")
        );
    }

    /// 一路往上都没有 .git（exe 被拷走）：退回启动目录
    #[test]
    fn dev_data_root_falls_back_to_the_launch_dir() {
        let cwd = std::env::current_dir().expect("当前目录可读");
        assert_eq!(dev_data_root_from(None), cwd.join(".wem_develop"));
    }

    /// 生产模式：数据根是用户主目录下的 .wem/。USERPROFILE 指向临时目录，
    /// 不碰真实家目录
    #[test]
    fn data_root_is_the_home_wem_dir_in_prod() {
        let _guard = lock_env();
        let home = tempfile::tempdir().expect("系统临时目录不可用");
        let previous_home = std::env::var_os("USERPROFILE");
        // SAFETY: ENV_LOCK 保证与同类测试串行，进程内独占修改
        unsafe {
            std::env::remove_var("WEM_DATA_ROOT");
            std::env::set_var("WEM_ENV", "prod");
            std::env::set_var("USERPROFILE", home.path());
        }
        let root = data_root();
        assert_eq!(root, home.path().join(".wem"));
        assert!(root.is_dir(), "首次访问应创建目录");
        // SAFETY: 同上
        unsafe {
            std::env::remove_var("WEM_ENV");
            match previous_home {
                Some(home) => std::env::set_var("USERPROFILE", home),
                None => std::env::remove_var("USERPROFILE"),
            }
        }
    }

    /// WEM_DATA_ROOT 覆盖一切：连生产模式都盖掉
    #[test]
    fn data_root_follows_the_explicit_override() {
        let _guard = lock_env();
        let tmp = tempfile::tempdir().expect("系统临时目录不可用");
        let tmp_root = tmp.path().to_path_buf();
        // SAFETY: ENV_LOCK 保证与同类测试串行，进程内独占修改
        unsafe {
            std::env::set_var("WEM_ENV", "prod");
            std::env::set_var("WEM_DATA_ROOT", &tmp_root);
        }
        assert_eq!(data_root(), tmp_root);
        // SAFETY: 同上
        unsafe {
            std::env::remove_var("WEM_DATA_ROOT");
            std::env::remove_var("WEM_ENV");
        }
    }

    /// 首次运行把目录骨架建好：会话、日志、本地模型目录都在数据根下
    #[test]
    fn ensure_layout_creates_the_skeleton() {
        let _guard = lock_env();
        let tmp = tempfile::tempdir().expect("系统临时目录不可用");
        let tmp_root = tmp.path().to_path_buf();
        // SAFETY: ENV_LOCK 保证与同类测试串行
        unsafe { std::env::set_var("WEM_DATA_ROOT", &tmp_root) };
        let root = ensure_layout();
        assert_eq!(root, tmp_root);
        for dir in ["sessions", "logs", "models/asr"] {
            assert!(tmp_root.join(dir).is_dir(), "{dir} 应被创建");
        }
        // SAFETY: 同上
        unsafe { std::env::remove_var("WEM_DATA_ROOT") };
    }
}
