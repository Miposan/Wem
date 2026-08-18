//! Slash 命令分派（从 app.rs 拆出）
//!
//! 所有方法都是 impl App 的扩展。通过子 struct 访问字段。

use crate::app::{App, AppPhase, ChatEntry};

/// Slash 命令描述条目（命令表 + 分派同源，供输入补全与 /help 展示）
pub struct SlashCommand { pub name: &'static str, pub desc: &'static str }

pub const COMMANDS: &[SlashCommand] = &[
    SlashCommand { name: "/help", desc: "Show commands & keys" },
    SlashCommand { name: "/quit", desc: "Exit" },
    SlashCommand { name: "/exit", desc: "Exit" },
    SlashCommand { name: "/clear", desc: "Clear conversation" },
    SlashCommand { name: "/new", desc: "Start a new session" },
    SlashCommand { name: "/resume", desc: "Resume a session" },
    SlashCommand { name: "/model", desc: "Show current model" },
    SlashCommand { name: "/theme", desc: "Show / switch color theme" },
    SlashCommand { name: "/cost", desc: "Show token usage" },
    SlashCommand { name: "/stats", desc: "Show agent run stats" },
    SlashCommand { name: "/status", desc: "Session status summary" },
    SlashCommand { name: "/compact", desc: "Compact context now" },
    SlashCommand { name: "/permissions", desc: "Show permission rules" },
    SlashCommand { name: "/diff", desc: "Show working-dir changes" },
    SlashCommand { name: "/init", desc: "Generate AGENTS.md for this project" },
    SlashCommand { name: "/history", desc: "Show entry count" },
];

impl App {
    pub fn cmd_candidates(&self) -> Vec<&'static SlashCommand> {
        if self.phase != AppPhase::Idle || !self.input.text.starts_with('/') {
            return Vec::new();
        }
        if self.input.text.contains(' ') {
            return Vec::new();
        }
        COMMANDS.iter().filter(|c| c.name.starts_with(&self.input.text)).collect()
    }

    /// Tab 补全：单候选直接补全；多候选补全到当前选中项
    pub(crate) fn complete_command(&mut self) {
        let cands: Vec<&str> = self.cmd_candidates().iter().map(|c| c.name).collect();
        match cands.len() {
            0 => {}
            1 => {
                self.input.text = format!("{} ", cands[0]);
                self.input.cursor = self.input.char_count();
            }
            _ => {
                let chosen = cands[self.input.cmd_selected.min(cands.len() - 1)];
                if self.input.text.trim() != chosen {
                    self.input.text = format!("{} ", chosen);
                    self.input.cursor = self.input.char_count();
                }
            }
        }
    }

    pub(crate) fn move_cmd_selection(&mut self, up: bool) {
        let n = self.cmd_candidates().len();
        if n == 0 {
            return;
        }
        self.input.cmd_selected = if up {
            self.input.cmd_selected.saturating_sub(1)
        } else {
            (self.input.cmd_selected + 1).min(n - 1)
        };
    }

    pub(crate) fn handle_slash_command(&mut self, cmd: &str) {
        match cmd {
            "/quit" | "/exit" => self.running = false,
            "/help" => {
                self.chat.entries.push(ChatEntry::SystemInfo { text: "Commands".into() });
                for c in COMMANDS {
                    self.chat.entries.push(ChatEntry::SystemInfo {
                        text: format!("  {:<12} {}", c.name, c.desc),
                    });
                }
                self.chat.entries.push(ChatEntry::SystemInfo { text: "Keys".into() });
                let keys: &[(&str, &str)] = &[
                    ("Enter", "Send message"),
                    ("Shift+Enter", "New line"),
                    ("Tab", "Complete /command"),
                    ("Ctrl+C", "Cancel reply / Exit"),
                    ("Shift+↑/↓", "Scroll chat"),
                    ("↑/↓", "History / pick command"),
                ];
                for (k, d) in keys {
                    self.chat.entries.push(ChatEntry::SystemInfo {
                        text: format!("  {:<12} {}", k, d),
                    });
                }
            }
            "/clear" => {
                self.chat.clear();
                self.chat.entries.push(ChatEntry::SystemInfo { text: "Conversation cleared.".into() });
            }
            "/resume" => {
                self.picker.pending_resume_picker = true;
            }
            "/new" => {
                self.picker.pending_new_session = true;
            }
            "/model" => {
                let models = self.agent.models.clone();
                self.chat.entries.push(ChatEntry::SystemInfo {
                    text: format!("Model: {}\n可用（/model <名称> 切换）: {}", self.env.model, models.join(", ")),
                });
            }
            cmd if cmd.starts_with("/model ") => {
                let name = cmd[7..].trim().to_string();
                if name.is_empty() {
                    let models = self.agent.models.clone();
                    self.chat.entries.push(ChatEntry::SystemInfo {
                        text: format!("Model: {}\n可用: {}", self.env.model, models.join(", ")),
                    });
                } else if self.agent.models.iter().any(|m| m == &name) {
                    self.agent.pending_model = Some(name);
                } else {
                    self.chat.entries.push(ChatEntry::Error {
                        text: format!("模型 '{name}' 未注册（/model 查看可用）"),
                    });
                }
            }
            "/theme" => {
                let names = crate::ui::theme::Theme::names();
                let current = crate::ui::theme::current_name();
                let list: Vec<String> = names
                    .iter()
                    .map(|n| if *n == current { format!("★ {n}") } else { format!("  {n}") })
                    .collect();
                self.chat.entries.push(ChatEntry::SystemInfo {
                    text: format!("Theme: {current}\n切换（/theme <名称>）:\n{}", list.join("\n")),
                });
            }
            cmd if cmd.starts_with("/theme ") => {
                let name = cmd[7..].trim().to_string();
                crate::ui::theme::set(crate::ui::theme::Theme::from_name(&name));
                let applied = crate::ui::theme::current_name();
                self.chat.entries.push(ChatEntry::SystemInfo {
                    text: format!("配色已切换 → {applied}"),
                });
            }
            "/cost" => {
                self.chat.entries.push(ChatEntry::SystemInfo {
                    text: format!("Tokens — input: {}, output: {}", self.env.total_input_tokens, self.env.total_output_tokens),
                });
            }
            "/history" => {
                self.chat.entries.push(ChatEntry::SystemInfo { text: format!("{} entries", self.chat.entries.len()) });
            }
            "/stats" => {
                self.picker.pending_stats = true;
            }
            "/status" => {
                // 会话状态汇总（数据全在 env：模型/上下文/token/git，纯同步展示）
                let ctx = if self.env.context_max > 0 {
                    format!("{} / {} ({}%)", self.env.context_used, self.env.context_max,
                        self.env.context_used * 100 / self.env.context_max)
                } else {
                    "-".to_string()
                };
                let branch = self.env.git_branch.clone().unwrap_or_else(|| "-".into());
                self.chat.entries.push(ChatEntry::SystemInfo { text: format!(
                    "room     {}
model    {}
context  {}
tokens   in {} · out {}
git      {} · {} dirty
entries  {}",
                    self.agent.chat_room_id,
                    self.env.model,
                    ctx,
                    self.env.total_input_tokens,
                    self.env.total_output_tokens,
                    branch,
                    self.env.git_dirty,
                    self.chat.entries.len(),
                )});
            }
            "/compact" => {
                self.picker.pending_compact = true;
            }
            "/permissions" => {
                self.picker.pending_permissions = true;
            }
            "/diff" => {
                self.picker.pending_diff = true;
            }
            "/init" => {
                // 学 Claude Code /init：让 agent 分析项目生成 AGENTS.md（走普通消息链路，
                // 工具/权限/上下文全套享受；已存在则先读再改进）
                self.agent.pending_message = Some(
                    "Analyze this codebase and create an AGENTS.md file at the working directory root. \
                     It should briefly cover: (1) build and test commands, (2) architecture overview \
                     (key modules and how they connect), (3) code conventions worth following. \
                     If AGENTS.md already exists, read it first and improve it in place. \
                     Keep it under 60 lines — concise, factual, no filler."
                        .into(),
                );
            }
            _ => {
                self.chat.entries.push(ChatEntry::Error { text: format!("Unknown command: {}", cmd) });
            }
        }
    }
}
