//! Slash 命令分派 + 补全（从 app.rs 拆出，降低 app.rs 复杂度）
//!
//! 所有方法都是 `impl App` 的扩展——Rust 允许 impl 块分布在不同文件，
//! 调用方无需改动（仍然是 `app.handle_slash_command()`）。

use crate::tui::app::{App, AppPhase, ChatEntry, SlashCommand, COMMANDS};
use wem_core::agent::session::SessionConfig;

impl App {
    pub fn cmd_candidates(&self) -> Vec<&'static SlashCommand> {
        if self.phase != AppPhase::Idle || !self.input.starts_with('/') {
            return Vec::new();
        }
        // 出现空格 = 命令已补全、进入参数态（如 "/color red"），不再提示候选
        if self.input.contains(' ') {
            return Vec::new();
        }
        COMMANDS.iter().filter(|c| c.name.starts_with(&self.input)).collect()
    }

    /// 移动命令候选选中项（↑/↓ 在 input 以 / 开头时触发）
    pub fn move_cmd_selection(&mut self, up: bool) {
        let n = self.cmd_candidates().len();
        if n == 0 {
            return;
        }
        self.cmd_selected = if up {
            self.cmd_selected.saturating_sub(1)
        } else {
            (self.cmd_selected + 1).min(n - 1)
        };
    }

    /// Tab 补全：单候选直接补全；多候选补全到当前选中项
    pub(crate) fn complete_command(&mut self) {
        let cands: Vec<&str> = self.cmd_candidates().iter().map(|c| c.name).collect();
        match cands.len() {
            0 => {}
            1 => {
                self.input = format!("{} ", cands[0]);
                self.cursor = self.char_count();
            }
            _ => {
                let chosen = cands[self.cmd_selected.min(cands.len() - 1)];
                if self.input.trim() != chosen {
                    self.input = format!("{} ", chosen);
                    self.cursor = self.char_count();
                }
            }
        }
    }

    pub(crate) fn handle_slash_command(&mut self, cmd: &str) {
        match cmd {
            "/quit" | "/exit" => self.running = false,
            "/help" => {
                self.entries.push(ChatEntry::SystemInfo { text: "Commands".into() });
                for c in COMMANDS {
                    self.entries.push(ChatEntry::SystemInfo {
                        text: format!("  {:<12} {}", c.name, c.desc),
                    });
                }
                self.entries.push(ChatEntry::SystemInfo { text: "Keys".into() });
                let keys: &[(&str, &str)] = &[
                    ("Enter", "Send message"),
                    ("Shift+Enter", "New line"),
                    ("Tab", "Complete /command"),
                    ("Ctrl+C", "Cancel reply / Exit"),
                    ("Shift+↑/↓", "Scroll chat"),
                    ("↑/↓", "History / pick command"),
                ];
                for (k, d) in keys {
                    self.entries.push(ChatEntry::SystemInfo {
                        text: format!("  {:<12} {}", k, d),
                    });
                }
            }
            "/clear" => {
                self.entries.clear();
                self.entries.push(ChatEntry::SystemInfo { text: "Conversation cleared.".into() });
            }
            "/resume" => {
                self.open_session_picker();
            }
            "/new" => {
                let mut config = SessionConfig::default();
                config.model = self.model.clone();
                let new_id = self.runtime.create_session(config);
                self.pending_resume = Some(new_id);
            }
            // 无参：列出当前模型 + 全部可用模型（路由层）
            "/model" => {
                let models = self.runtime.list_models();
                self.entries.push(ChatEntry::SystemInfo {
                    text: format!("Model: {}\n可用（/model <名称> 切换）: {}", self.model, models.join(", ")),
                });
            }
            // 带参：切换模型（pending，tick 异步执行）
            cmd if cmd.starts_with("/model ") => {
                let name = cmd[7..].trim().to_string();
                if name.is_empty() {
                    let models = self.runtime.list_models();
                    self.entries.push(ChatEntry::SystemInfo {
                        text: format!("Model: {}\n可用: {}", self.model, models.join(", ")),
                    });
                } else if self.runtime.resolve_model(&name).is_some() {
                    self.pending_model = Some(name);
                } else {
                    self.entries.push(ChatEntry::Error {
                        text: format!("模型 '{name}' 未注册（/model 查看可用）"),
                    });
                }
            }
            // 配色方案：无参列出全部（标星当前），带参切换
            "/theme" => {
                let names = crate::tui::ui::theme::Theme::names();
                let current = crate::tui::ui::theme::current_name();
                let list: Vec<String> = names
                    .iter()
                    .map(|n| if *n == current { format!("★ {n}") } else { format!("  {n}") })
                    .collect();
                self.entries.push(ChatEntry::SystemInfo {
                    text: format!("Theme: {current}\n切换（/theme <名称>）:\n{}", list.join("\n")),
                });
            }
            cmd if cmd.starts_with("/theme ") => {
                let name = cmd[7..].trim().to_string();
                crate::tui::ui::theme::set(crate::tui::ui::theme::Theme::from_name(&name));
                let applied = crate::tui::ui::theme::current_name();
                self.entries.push(ChatEntry::SystemInfo {
                    text: format!("配色已切换 → {applied}"),
                });
            }
            "/cost" => {
                self.entries.push(ChatEntry::SystemInfo {
                    text: format!("Tokens — input: {}, output: {}", self.total_input_tokens, self.total_output_tokens),
                });
            }
            "/history" => {
                self.entries.push(ChatEntry::SystemInfo { text: format!("{} entries", self.entries.len()) });
            }
            _ => {
                self.entries.push(ChatEntry::Error { text: format!("Unknown command: {}", cmd) });
            }
        }
    }
}
