//! Slash 命令分派（从 app.rs 拆出）
//!
//! 所有方法都是 `impl App` 的扩展。通过子 struct 访问字段。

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
            _ => {
                self.chat.entries.push(ChatEntry::Error { text: format!("Unknown command: {}", cmd) });
            }
        }
    }
}
