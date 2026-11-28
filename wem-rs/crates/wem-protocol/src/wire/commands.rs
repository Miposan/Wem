//! 内置命令表 —— 客户端补全/帮助的单一来源
//!
//! 命令的「执行」归各客户端（/sessions 是界面行为、/compact 是一次 RPC），
//! 但「有哪些命令、什么描述」只有一份出处：TUI 的补全与帮助、Web / VSCode
//! 的命令面板都从这里取（此前 TUI 与 Web 各维护一份清单靠注释互指防漂移）。
//! daemon 经 session.commands RPC 下发本表。

use serde::Serialize;

/// 一条内置命令（名称 + 一行描述）
#[derive(Serialize)]
pub struct BuiltinCommand {
    pub name: &'static str,
    pub desc: &'static str,
}

/// 内置命令全集（增删只改这里）
pub const BUILTIN_COMMANDS: &[BuiltinCommand] = &[
    BuiltinCommand {
        name: "/help",
        desc: "Show commands & keys",
    },
    BuiltinCommand {
        name: "/quit",
        desc: "Exit",
    },
    BuiltinCommand {
        name: "/exit",
        desc: "Exit",
    },
    BuiltinCommand {
        name: "/clear",
        desc: "Clear conversation",
    },
    BuiltinCommand {
        name: "/new",
        desc: "Start a new session",
    },
    BuiltinCommand {
        name: "/sessions",
        desc: "Back to session list",
    },
    BuiltinCommand {
        name: "/model",
        desc: "Switch model; /model default = global",
    },
    BuiltinCommand {
        name: "/config",
        desc: "Model settings",
    },
    BuiltinCommand {
        name: "/theme",
        desc: "Show / switch color theme",
    },
    BuiltinCommand {
        name: "/cost",
        desc: "Show token usage",
    },
    BuiltinCommand {
        name: "/stats",
        desc: "Show agent run stats",
    },
    BuiltinCommand {
        name: "/status",
        desc: "Session status summary",
    },
    BuiltinCommand {
        name: "/context",
        desc: "Inspect next-step context",
    },
    BuiltinCommand {
        name: "/compact",
        desc: "Compact context now",
    },
    BuiltinCommand {
        name: "/permissions",
        desc: "Show permission rules",
    },
    BuiltinCommand {
        name: "/rewind",
        desc: "Rewind conversation and bound edits",
    },
    BuiltinCommand {
        name: "/search",
        desc: "Search this session's history",
    },
    BuiltinCommand {
        name: "/diff",
        desc: "Show working-dir changes",
    },
    BuiltinCommand {
        name: "/init",
        desc: "Generate AGENTS.md for this folder",
    },
    BuiltinCommand {
        name: "/history",
        desc: "Show entry count",
    },
];

/// session.commands 的返回：整张内置命令表。
///
/// 借的是那张静态表本身（不给每次请求重新分配一遍）；出线形状与表一致，
/// 客户端拿到的 commands 就是它。
#[derive(Serialize)]
pub struct CommandList {
    pub commands: &'static [BuiltinCommand],
}
