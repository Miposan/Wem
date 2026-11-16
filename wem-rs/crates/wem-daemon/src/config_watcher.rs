//! 配置热重载监听 —— wem.json 变更自动生效（无感热更新）
//!
//! 语义（与 SessionManager::reload_config 对齐）：
//! - 保存即生效：监听配置文件所在目录（编辑器原子保存是写临时文件 + rename，
//!   监听文件本体会在 rename 后失效；监听目录按文件名过滤才稳）
//! - 防抖：事件风暴归并为一次重载（保存后 300ms 静默窗口）
//! - 失败静默保留旧配置：写到一半的 JSON 保存只记 warn，等下次保存再试，
//!   绝不把用户配置炸掉、绝不打扰用户
//! - 生效时机：下一轮 loop（正在跑的 loop 不中断）
//!
//! 事件桥接：notify 回调在其内部线程触发（同步上下文），
//! 经无界 mpsc 转发进 tokio runtime，防抖与重载在 async task。

use std::path::PathBuf;
use std::sync::Arc;

use notify::Watcher;

use crate::DaemonState;

/// 防抖静默窗口：最后一次事件后等这么多毫秒才重载
const DEBOUNCE_MS: u64 = 300;

/// 启动配置监听（daemon 启动时调用一次）。文件缺失/监听失败只记日志，不影响 daemon 运行
pub(crate) fn spawn(state: Arc<DaemonState>) {
    let config_path = wem_protocol::paths::config_path();

    // 监听目录 + 目标文件名（原子保存 rename 后目录监听依然有效）。
    // 相对路径（默认 "wem.json"）的 parent 是空串——回退当前目录，否则默认配置下热重载不启动
    let dir = config_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    // 路径以 .. 或根结尾时 file_name 为 None：热重载降级为不可用，
    // 与下面「监听失败只 warn」同一策略——不值得为它 panic 整个 daemon
    let Some(file_name) = config_path.file_name().map(|n| n.to_os_string()) else {
        tracing::warn!(
            "配置路径没有文件名（{}），热重载不可用",
            config_path.display()
        );
        return;
    };

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let mut watcher =
        match notify::recommended_watcher(move |ev: Result<notify::Event, notify::Error>| {
            let Ok(ev) = ev else { return };
            // 只关心目标文件的写入/重命名落地（create + rename 两种到达形态都算）
            let hit = ev.paths.iter().any(|p| p.file_name() == Some(&file_name))
                && matches!(
                    ev.kind,
                    notify::EventKind::Modify(_) | notify::EventKind::Create(_)
                );
            if hit {
                let _ = tx.send(());
            }
        }) {
            Ok(w) => w,
            Err(e) => {
                tracing::warn!("文件监听初始化失败（热重载不可用）: {e}");
                return;
            }
        };

    if let Err(e) = watcher.watch(&dir, notify::RecursiveMode::NonRecursive) {
        tracing::warn!("监听配置目录失败（热重载不可用）: {} — {e}", dir.display());
        return;
    }

    // watcher 必须活过整个进程：move 进 task 闭包
    tokio::spawn(async move {
        let _watcher = watcher; // 持有即监听，drop 即停止
        loop {
            // 等首个事件 → 静默窗口内还有事件就重置等待 → 安静了才重载一次
            if rx.recv().await.is_none() {
                return; // 发送端全部 drop（不会发生，防御性退出）
            }
            loop {
                tokio::time::sleep(std::time::Duration::from_millis(DEBOUNCE_MS)).await;
                if rx.try_recv().is_err() {
                    break; // 窗口期内无新事件，安静了
                }
                // 窗口期内还有事件：继续等（防抖重置）
            }
            let reload_result = crate::config_file::read_config().and_then(|cfg| {
                let result = state.session_manager.reload_config(&cfg);
                // agent 与 audio 同属一次两阶段提交：构建全成后才一起换，
                // 失败时两边都保留旧态。
                if result.is_ok() {
                    state
                        .audio
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .clone_from(&cfg.audio);
                    crate::config_file::commit_config(cfg);
                }
                result
            });
            match reload_result {
                Ok(summary) => {
                    tracing::info!(
                        "配置热重载完成：default_model={} providers={}",
                        summary.default_model,
                        summary.provider_count
                    );
                }
                Err(e) => {
                    // 用户写到一半保存的常见形态：保留旧配置，下次保存自动再试
                    tracing::warn!("配置热重载失败（保留旧配置）: {e}");
                }
            }
        }
    });
}
