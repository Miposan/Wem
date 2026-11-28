//! stdio 子进程的启动：把配置里的 command 变成一个真能起得来的进程
//!
//! Windows 上这一层不可省。std 的 resolve_exe 只给不带后缀的名字补 .exe
//! （CreateProcess 也只认这个后缀），不会照 PATHEXT 去找 .cmd；而 npm 生态的
//! MCP server 基本都写成 npx -y <包名>，机器上的 npx 实际是 npx.cmd。于是
//! cmd.exe 里打得开的命令，程序写进配置却报 program not found。
//!
//! 所以先按配置原样起（正常情况与非 Windows 平台都走这一条），起不来且是
//! NotFound 时，再按 PATH + PATHEXT 找同名的可执行，找到就用完整路径起。
//! .cmd/.bat 由 std 自己包成 cmd.exe /c（make_bat_command_line，参数按 Windows
//! 的规则重新转义），这里不自己拼 cmd /c：那会把参数再过一遍 cmd 的解析，
//! @scope/name 这类串与引号都得自己担保。

use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use rmcp::transport::child_process::TokioChildProcess;
use wem_protocol::settings::McpServerConfig;

use super::transport::{expand_env, process_env};

// ─── 起进程 ────────────────────────────────────────────────────────

/// 起一个 server 子进程。查找用的 PATH 与 PATHEXT 取本进程的环境变量
pub(super) fn spawn(cfg: &McpServerConfig) -> Result<TokioChildProcess, String> {
    spawn_in(
        cfg,
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("PATHEXT").as_deref(),
    )
}

/// spawn 的本体。PATH 与 PATHEXT 由调用方交进来：生产走环境变量，用例注入临时
/// 目录（进程级环境变量会被并行的用例互相踩到）
fn spawn_in(
    cfg: &McpServerConfig,
    path_var: Option<&OsStr>,
    pathext: Option<&OsStr>,
) -> Result<TokioChildProcess, String> {
    let env = resolve_env(cfg)?;
    let error = match spawn_with(cfg, OsStr::new(&cfg.command), &env) {
        Ok(transport) => return Ok(transport),
        Err(error) => error,
    };
    // 补全只管 Windows 上不带目录的命令名：POSIX 的 execve 没有 PATHEXT 这回事，
    // 绝对路径写全了还不存在就是配置错了，替它猜后缀只会把错误藏起来
    let completable = cfg!(windows)
        && error.kind() == ErrorKind::NotFound
        && !Path::new(&cfg.command).is_absolute();
    if !completable {
        return Err(format!("spawn '{}' failed: {error}", cfg.command));
    }
    match resolve_through_pathext(&cfg.command, path_var, pathext) {
        // 路径在、却还是起不来（权限、缺 dll、脚本里语法错）：原因里带上补全后的
        // 路径，用户才知道程序找的不是他写下的那个名字
        Ok(found) => spawn_with(cfg, found.as_os_str(), &env)
            .map_err(|error| format!("spawn '{}' failed: {error}", found.display())),
        Err(candidates) => Err(format!(
            "spawn '{}' failed: program not found: 试过 {}",
            cfg.command,
            candidates.join("、")
        )),
    }
}

/// 起一次。program 由调用方定：先按配置原样，补全之后再按完整路径
fn spawn_with(
    cfg: &McpServerConfig,
    program: &OsStr,
    env: &[(String, String)],
) -> std::io::Result<TokioChildProcess> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(&cfg.args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit());
    for (key, value) in env {
        cmd.env(key, value);
    }
    TokioChildProcess::new(cmd)
}

/// 配置里的 env 值在这里展开 ${VAR}。缺变量就让这个 server 连不上，原因写明
/// 缺的是哪个（见 transport::expand_env）
fn resolve_env(cfg: &McpServerConfig) -> Result<Vec<(String, String)>, String> {
    cfg.env
        .iter()
        .map(|(key, value)| {
            let value =
                expand_env(value, process_env).map_err(|error| format!("env[{key}]: {error}"))?;
            Ok((key.clone(), value))
        })
        .collect()
}

// ─── 命令补全 ──────────────────────────────────────────────────────

/// PATHEXT 没设时的缺省值：cmd.exe 用的就是这四个（注册表里的值通常与它一致）
const DEFAULT_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD";

/// 照 cmd.exe 的规矩把命令名补成一个存在的文件，返回完整路径。
///
/// 找不到时把试过的名字交回去：这条原因会显示在 TUI 的 MCP 那一行和
/// source_get 里，用户要能一眼看出是 PATH 上没有这个命令，而不是配置写错了
fn resolve_through_pathext(
    command: &str,
    path_var: Option<&OsStr>,
    pathext: Option<&OsStr>,
) -> Result<PathBuf, Vec<String>> {
    let names = candidate_names(command, pathext);
    let dirs = search_dirs(command, path_var);
    for name in &names {
        for dir in &dirs {
            let candidate = dir.join(name);
            // 目录也算「存在」：这里要的是能起进程的东西
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    Err(names)
}

/// 依次要试的文件名：原名，再加 PATHEXT 里的每个后缀。名字已经带着其中一个
/// 后缀时不再叠（npx.cmd 前面不必再挂一遍 .cmd）。
///
/// 后缀统一转小写：Windows 的文件系统不分大小写，而 PATHEXT 里通常写全大写，
/// 照原样拼出来的候选名在日志与用例里跟磁盘上的 foo.cmd 对不上
fn candidate_names(command: &str, pathext: Option<&OsStr>) -> Vec<String> {
    let base = Path::new(command)
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or(command);
    let suffixes: Vec<String> = pathext
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_else(|| DEFAULT_PATHEXT.to_string())
        .split(';')
        .filter(|suffix| !suffix.is_empty())
        .map(str::to_ascii_lowercase)
        .collect();
    let mut names = vec![base.to_string()];
    if !suffixes
        .iter()
        .any(|suffix| base.to_ascii_lowercase().ends_with(suffix.as_str()))
    {
        names.extend(suffixes.iter().map(|suffix| format!("{base}{suffix}")));
    }
    names
}

/// 去哪里找：命令自带目录（.\tools\server）就在那个目录里找，只有一个名字时
/// 才挨个走 PATH
fn search_dirs(command: &str, path_var: Option<&OsStr>) -> Vec<PathBuf> {
    match Path::new(command).parent() {
        Some(parent) if !parent.as_os_str().is_empty() => vec![parent.to_path_buf()],
        _ => path_var
            .map(|path| std::env::split_paths(path).collect())
            .unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::fs;

    /// 每个用例一个临时目录：并行跑的用例互不干扰
    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wem-mcp-command-{tag}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&dir).expect("临时目录应建得出来");
        dir
    }

    fn config(command: &str, args: &[&str]) -> McpServerConfig {
        McpServerConfig {
            name: "zai".to_string(),
            command: command.to_string(),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            env: HashMap::new(),
            url: None,
            headers: HashMap::new(),
        }
    }

    // ─── 补全 ──────────────────────────────────────────────────────

    /// 盘上只有 foo.cmd，配置里写的是 foo：补全要把这个后缀接上
    #[test]
    fn completion_finds_a_cmd_only_command() {
        let dir = temp_dir("cmd");
        let script = dir.join("foo.cmd");
        fs::write(&script, "@echo off\r\n").expect("脚本应写得出来");

        assert_eq!(
            resolve_through_pathext(
                "foo",
                Some(dir.as_os_str()),
                Some(OsStr::new(DEFAULT_PATHEXT))
            ),
            Ok(script.clone())
        );
        fs::remove_dir_all(&dir).expect("临时目录应删得掉");
    }

    /// 一个都没有时把试过的候选交回去：界面上要能看出是 PATH 上没这个命令
    #[test]
    fn completion_reports_every_candidate_it_tried() {
        let dir = temp_dir("miss");

        assert_eq!(
            resolve_through_pathext(
                "npx",
                Some(dir.as_os_str()),
                Some(OsStr::new(DEFAULT_PATHEXT))
            ),
            Err(vec![
                "npx".to_string(),
                "npx.com".to_string(),
                "npx.exe".to_string(),
                "npx.bat".to_string(),
                "npx.cmd".to_string(),
            ])
        );
        fs::remove_dir_all(&dir).expect("临时目录应删得掉");
    }

    /// 已经带着 .cmd 的名字不再叠后缀；PATHEXT 没设时按 cmd.exe 的缺省那四个来
    #[test]
    fn a_name_that_already_has_a_suffix_is_taken_as_is() {
        assert_eq!(
            candidate_names("npx.cmd", None),
            vec!["npx.cmd".to_string()]
        );
        assert_eq!(
            candidate_names("npx", None),
            vec![
                "npx".to_string(),
                "npx.com".to_string(),
                "npx.exe".to_string(),
                "npx.bat".to_string(),
                "npx.cmd".to_string(),
            ]
        );
    }

    /// 写成带目录的路径就在那个目录里补全，不外扩到 PATH
    #[test]
    fn a_command_with_a_directory_is_completed_there() {
        let dir = temp_dir("dir");
        let tools = dir.join("tools");
        fs::create_dir_all(&tools).expect("目录应建得出来");
        let script = tools.join("server.cmd");
        fs::write(&script, "@echo off\r\n").expect("脚本应写得出来");

        assert_eq!(
            resolve_through_pathext(
                &tools.join("server").to_string_lossy(),
                None,
                Some(OsStr::new(DEFAULT_PATHEXT))
            ),
            Ok(script.clone())
        );
        fs::remove_dir_all(&dir).expect("临时目录应删得掉");
    }

    // ─── 起进程 ────────────────────────────────────────────────────

    /// 完全不存在时，失败原因带上试过的候选。别处（TUI 的 MCP 那一行、
    /// source_get）读的就是这条原因，文案是对外契约
    #[cfg(windows)]
    #[tokio::test]
    async fn a_missing_command_reports_the_candidates() {
        let dir = temp_dir("missing");
        let outcome = spawn_in(
            &config("npx", &["-y", "@z_ai/mcp-server"]),
            Some(dir.as_os_str()),
            Some(OsStr::new(DEFAULT_PATHEXT)),
        );

        let Err(message) = outcome else {
            panic!("空目录里不该找到 npx");
        };
        assert_eq!(
            message,
            "spawn 'npx' failed: program not found: 试过 npx、npx.com、npx.exe、npx.bat、npx.cmd"
        );
        fs::remove_dir_all(&dir).expect("临时目录应删得掉");
    }

    /// 绝对路径不做补全：写全了还不存在就是配置错了，原因里不该冒出候选清单
    #[cfg(windows)]
    #[tokio::test]
    async fn an_absolute_path_is_not_completed() {
        let dir = temp_dir("absolute");
        let outcome = spawn_in(
            &config(
                &dir.join("npx").to_string_lossy(),
                &["-y", "@z_ai/mcp-server"],
            ),
            Some(dir.as_os_str()),
            Some(OsStr::new(DEFAULT_PATHEXT)),
        );

        let Err(message) = outcome else {
            panic!("不存在的绝对路径不该起得来");
        };
        assert!(!message.contains("试过"), "绝对路径不该走补全: {message}");
        fs::remove_dir_all(&dir).expect("临时目录应删得掉");
    }

    /// 机器上只有 .cmd 的可执行也能起，参数原样到达——这就是 npx 在 Windows 上
    /// 的样子（一个 .cmd 转发的 node 脚本）。脚本把收到的参数写进文件
    #[cfg(windows)]
    #[tokio::test]
    async fn a_cmd_on_the_path_is_spawned_with_its_args_verbatim() {
        let dir = temp_dir("shim");
        let record = dir.join("args.txt");
        let script = dir.join("wem-npx.cmd");
        // %~1 去掉 cmd 补上的引号；写文件而不是 echo 到 stdout：这个进程的
        // stdout 是 MCP 的通道，不该混进别的东西
        fs::write(
            &script,
            format!("@echo off\r\n> \"{}\" echo %~1 %~2\r\n", record.display()),
        )
        .expect("脚本应写得出来");

        let transport = spawn_in(
            &config("wem-npx", &["-y", "@z_ai/mcp-server"]),
            Some(dir.as_os_str()),
            Some(OsStr::new(DEFAULT_PATHEXT)),
        )
        .expect("补全后应能起 .cmd");

        // 等脚本自己退出再读文件：不猜它什么时候写完
        let mut child = transport.into_inner().expect("刚起的子进程还在");
        let status = Box::into_pin(child.wait()).await.expect("子进程应能等");
        assert!(status.success(), "{status:?}");
        assert_eq!(
            fs::read_to_string(&record).expect("脚本应写出参数").trim(),
            "-y @z_ai/mcp-server"
        );
        fs::remove_dir_all(&dir).expect("临时目录应删得掉");
    }
}
