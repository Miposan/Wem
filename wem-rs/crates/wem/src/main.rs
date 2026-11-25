//! wem 二进制入口 — CLI 定义 + 命令分发
//!
//! 一个 exe 三个模式：默认是终端客户端（wem-tui 库），`wem daemon` 是服务
//! 模式（wem-daemon 库），`wem run` 是非交互执行。这个 crate 只把两个库装成
//! 一份可执行文件并分发命令，自身不含业务逻辑。
//!
//! 用法：wem [-C <dir>]                      终端客户端
//!       wem daemon [--host H] [--port P]    服务模式（常驻后台）
//!       wem run -p "<prompt>"               非交互执行（脚本/CI）
//!
//! 工作目录是文件夹的锚点（对齐 Codex -C/--cd）：会话归属、列表过滤、接续校验都基于它。

mod architecture;
mod client;
mod env;
mod headless;
mod process;

use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "wem",
    version = wem_protocol::GIT_VERSION,
    about = "Wem — 终端客户端 + 常驻后台（daemon 子命令）"
)]
struct Args {
    /// 指定工作目录（文件夹锚点：会话归属/列表过滤基于它）
    #[arg(short = 'C', long = "cd", value_name = "DIR")]
    cd: Option<PathBuf>,

    /// 开输入延迟分段追踪（read→handle→frame + 字间隔），日志写 %TEMP%\wem-input-trace.log。
    /// 性能问题的第一步永远是先开它拿数据（等价于环境变量 WEM_TUI_TRACE_INPUT=1，
    /// 但不用记两个 shell 各自的设变量语法）
    #[arg(long = "trace-input")]
    trace_input: bool,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// 服务模式：常驻后台（HTTP/WS），终端与桌面端的共用内核
    Daemon {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        // 开发构建默认偏移一档（见 wem_protocol::config::default_port）
        #[arg(long, default_value_t = wem_protocol::config::default_port())]
        port: u16,
    },
    /// 非交互执行：发一条指令，流式输出到 stdout，退出码反映成败（脚本/CI 用）
    Run {
        /// 要执行的指令
        #[arg(short = 'p', long = "print", value_name = "PROMPT")]
        prompt: String,
    },
    /// 打印数据目录布局：配置、数据库、日志、会话、本地模型各在哪
    Paths,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    if args.trace_input {
        // 与 WEM_TUI_TRACE_INPUT=1 等价：run.rs 只认这个开关。
        // unsafe 合法：此刻还在 main 顶部、单线程阶段，没有别的线程在读环境变量
        unsafe { std::env::set_var("WEM_TUI_TRACE_INPUT", "1") };
    }
    match args.command {
        Some(Command::Daemon { host, port }) => {
            wem_daemon::daemon_main::run_daemon(&host, port).await?
        }
        Some(Command::Run { prompt }) => {
            let port = env::resolve_port();
            let working_dir = env::resolve_working_dir(args.cd)?;
            let code = headless::run_headless(prompt, port, working_dir).await;
            std::process::exit(code);
        }
        Some(Command::Paths) => print_paths(),
        None => client::run_tui(args.cd).await?,
    }
    Ok(())
}

/// `wem paths`：安装排障的第一站——东西到底放在哪，一条命令看清
fn print_paths() {
    use wem_protocol::paths;
    let mode = if paths::is_dev() { "开发" } else { "生产" };
    println!("Wem 数据目录（{mode}模式）");
    println!("  数据根    {}", paths::data_root().display());
    println!("  配置      {}", paths::config_path().display());
    println!(
        "  数据库    {}（wem.json 的 database.path 或 WEM_DB_PATH 可覆盖）",
        paths::default_db_path().display()
    );
    println!("  日志      {}", paths::log_dir().display());
    println!("  会话      {}", paths::sessions_root().display());
    println!(
        "  本地模型  {}",
        paths::data_root().join("models").join("asr").display()
    );
}
