//! Slash 命令分派（从 app.rs 拆出）
//!
//! 所有方法都是 impl App 的扩展。通过子 struct 访问字段。

use crate::app::{App, AppPhase, ChatEntry};

/// Slash 命令描述条目（命令表 + 分派同源，供输入补全与 /help 展示）
pub struct SlashCommand { pub name: &'static str, pub desc: &'static str }

/// 补全候选（内置 + 自定义统一后的展示单元）
pub struct CmdCandidate {
    pub name: String,
    pub desc: String,
    /// 历史使用次数（排序用，不渲染）
    pub uses: u64,
}

pub const COMMANDS: &[SlashCommand] = &[
    SlashCommand { name: "/help", desc: "Show commands & keys" },
    SlashCommand { name: "/quit", desc: "Exit" },
    SlashCommand { name: "/exit", desc: "Exit" },
    SlashCommand { name: "/clear", desc: "Clear conversation" },
    SlashCommand { name: "/new", desc: "Start a new session" },
    SlashCommand { name: "/resume", desc: "Resume a session" },
    SlashCommand { name: "/model", desc: "Show current model" },
    SlashCommand { name: "/config", desc: "Model settings" },
    SlashCommand { name: "/theme", desc: "Show / switch color theme" },
    SlashCommand { name: "/cost", desc: "Show token usage" },
    SlashCommand { name: "/stats", desc: "Show agent run stats" },
    SlashCommand { name: "/status", desc: "Session status summary" },
    SlashCommand { name: "/compact", desc: "Compact context now" },
    SlashCommand { name: "/permissions", desc: "Show permission rules" },
    SlashCommand { name: "/agents", desc: "List sub-agents" },
    SlashCommand { name: "/diff", desc: "Show working-dir changes" },
    SlashCommand { name: "/init", desc: "Generate AGENTS.md for this project" },
    SlashCommand { name: "/history", desc: "Show entry count" },
];

impl App {
    /// 命令补全候选（内置 + 自定义合并；按使用频率降序——常用命令浮在
    /// 最前，没记过的保持表序；刷新在按键侧 refresh_custom_commands）
    pub fn cmd_candidates(&self) -> Vec<CmdCandidate> {
        if self.phase != AppPhase::Idle || !self.input.text.starts_with('/') {
            return Vec::new();
        }
        if self.input.text.contains(' ') {
            return Vec::new();
        }
        let prefix = self.input.text.as_str();
        let mut cands: Vec<CmdCandidate> = COMMANDS
            .iter()
            .map(|c| (c.name, c.desc))
            .chain(self.custom_commands.iter().map(|c| (c.name.as_str(), c.desc.as_str())))
            .filter(|(n, _)| n.starts_with(prefix))
            .map(|(n, d)| CmdCandidate { name: n.to_string(), desc: d.to_string(), uses: 0 })
            .collect();
        for c in &mut cands {
            c.uses = self.command_stats.get(&c.name).copied().unwrap_or(0);
        }
        // 常用优先（降序）；Rust 的 sort_by_key 是稳定排序，次数相同保持原表序
        cands.sort_by_key(|c| std::cmp::Reverse(c.uses));
        cands
    }

    /// 记录命令使用（计数 +1 并落盘 tui-state.json，驱动补全排序）
    fn record_command_use(&mut self, cmd: &str) {
        let Some(name) = cmd.split_whitespace().next() else { return };
        *self.command_stats.entry(name.to_string()).or_insert(0) += 1;
        self.save_state();
    }

    /// 自定义命令刷新（命令输入期间每次按键检查；mtime 签名一致时零读盘，
    /// 改完命令文件下一次按键即生效）
    pub(crate) fn refresh_custom_commands(&mut self) {
        let mut sig: Vec<(std::path::PathBuf, Option<std::time::SystemTime>)> = Vec::new();
        for dir in custom_command_dirs() {
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.extension().is_some_and(|e| e == "md") {
                        let mtime = entry.metadata().and_then(|m| m.modified()).ok();
                        sig.push((path, mtime));
                    }
                }
            }
        }
        if sig == self.custom_cmds_sig {
            return;
        }
        self.custom_cmds_sig = sig;
        self.custom_commands = load_custom_commands();
    }

    /// Tab 补全：单候选直接补全；多候选补全到当前选中项
    pub(crate) fn complete_command(&mut self) {
        let cands: Vec<String> = self.cmd_candidates().iter().map(|c| c.name.clone()).collect();
        match cands.len() {
            0 => {}
            1 => {
                self.input.text = format!("{} ", cands[0]);
                self.input.cursor = self.input.char_count();
            }
            _ => {
                let chosen = cands[self.input.cmd_selected.min(cands.len() - 1)].clone();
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
        self.record_command_use(cmd);
        match cmd {
            "/quit" | "/exit" => self.running = false,
            // /help 与 ? 键共用帮助浮层（按键速查 + 命令列表）
            "/help" => self.open_help_overlay(),
            "/clear" => {
                self.chat.clear();
                self.chat.push_entry(ChatEntry::SystemInfo { text: "Conversation cleared.".into() });
            }
            "/resume" => {
                self.picker.pending_resume_picker = true;
            }
            "/new" => {
                self.picker.pending_new_session = true;
            }
            // 无参弹模型选择浮层（↑↓ 选、Enter 切换）
            "/model" => self.open_model_picker(),
            // 模型配置表单（懒打开：tick 异步拉 agent.config.read）
            "/config" => {
                self.config_form.pending_open = true;
            }
            cmd if cmd.starts_with("/model ") => {
                let name = cmd[7..].trim().to_string();
                if name.is_empty() {
                    let models = self.agent.models.clone();
                    self.chat.push_entry(ChatEntry::SystemInfo {
                        text: format!("Model: {}\n可用: {}", self.env.model, models.join(", ")),
                    });
                } else if self.agent.models.iter().any(|m| m == &name) {
                    self.agent.pending_model = Some(name);
                } else {
                    self.chat.push_entry(ChatEntry::Error {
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
                self.chat.push_entry(ChatEntry::SystemInfo {
                    text: format!("Theme: {current}\n切换（/theme <名称>）:\n{}", list.join("\n")),
                });
            }
            cmd if cmd.starts_with("/theme ") => {
                let name = cmd[7..].trim().to_string();
                crate::ui::theme::set(crate::ui::theme::Theme::from_name(&name));
                let applied = crate::ui::theme::current_name();
                self.chat.push_entry(ChatEntry::SystemInfo {
                    text: format!("配色已切换 → {applied}"),
                });
            }
            "/cost" => {
                self.chat.push_entry(ChatEntry::SystemInfo {
                    text: format!("Tokens — input: {}, output: {}", self.env.total_input_tokens, self.env.total_output_tokens),
                });
            }
            "/history" => {
                self.chat.push_entry(ChatEntry::SystemInfo { text: format!("{} entries", self.chat.entries.len()) });
            }
            "/stats" => {
                self.picker.pending_stats = true;
            }
            "/status" => {
                // 会话状态汇总（数据全在 env：模型/上下文/token/git，纯同步展示）
                let ctx = if self.env.context_max > 0 {
                    let compact_tag = match self.env.compact {
                        wem_protocol::context::CompactStatus::Running => "（后台压缩中）",
                        wem_protocol::context::CompactStatus::Pending => "（压缩待应用）",
                        wem_protocol::context::CompactStatus::Idle => "",
                    };
                    format!("{} / {} ({}%){}", self.env.context_used, self.env.context_max,
                        self.env.context_used * 100 / self.env.context_max, compact_tag)
                } else {
                    "-".to_string()
                };
                let branch = self.env.git_branch.clone().unwrap_or_else(|| "-".into());
                // 按来源分账：「上下文被什么吃掉了」（降序，占比 ≥1% 才显示）
                let breakdown = if self.env.by_source.is_empty() {
                    String::new()
                } else {
                    let total = self.env.by_source.iter().map(|(_, v)| v).sum::<u32>().max(1);
                    let parts: Vec<String> = self.env.by_source.iter()
                        .filter(|(_, v)| *v * 100 / total >= 1)
                        .map(|(s, v)| format!("{} {}", s, v))
                        .collect();
                    format!("\nbreakdown  {}", parts.join(" · "))
                };
                self.chat.push_entry(ChatEntry::SystemInfo { text: format!(
                    "project  {}
session     {}
model    {}
context  {}
tokens   in {} · out {}
git      {} · {} dirty
entries  {}{}",
                    wem_protocol::project::project_name(&self.env.working_dir),
                    self.agent.session_id,
                    self.env.model,
                    ctx,
                    self.env.total_input_tokens,
                    self.env.total_output_tokens,
                    branch,
                    self.env.git_dirty,
                    self.chat.entries.len(),
                    breakdown,
                )});
            }
            "/compact" => {
                self.picker.pending_compact = true;
            }
            "/permissions" => {
                self.picker.pending_permissions = true;
            }
            "/agents" => {
                self.sub_agents.pending_roster = true;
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
                // 自定义斜杠命令（.wem/commands/*.md）：模板展开 $ARGUMENTS 后走消息链路
                if let Some(text) = self.try_custom_command(cmd) {
                    self.chat.push_entry(ChatEntry::UserMessage { text: text.clone() });
                    self.input.history.push(text.clone());
                    self.input.history_index = 0;
                    self.phase = crate::app::AppPhase::Thinking;
                    self.chat.streaming_text.clear();
                    self.chat.streaming_thinking.clear();
                    self.scroll.auto_follow = true;
                    self.agent.pending_message = Some(text);
                } else {
                    self.chat.push_entry(ChatEntry::Error { text: format!("Unknown command: {}", cmd) });
                }
            }
        }
    }

    /// 自定义命令命中：/name args → 模板 $ARGUMENTS 展开。未命中返回 None。
    /// （cmd 形如 "/foo bar baz"，与内置命令互斥——命中即不落内置 Unknown 分支）
    fn try_custom_command(&self, cmd: &str) -> Option<String> {
        let (name, args) = match cmd.split_once(' ') {
            Some((n, rest)) => (n, rest.trim()),
            None => (cmd, ""),
        };
        let custom = self.custom_commands.iter().find(|c| c.name == name)?;
        Some(custom.template.replace("$ARGUMENTS", args))
    }
}

// ─── 自定义命令（.wem/commands）───────────────────────────────

/// 自定义斜杠命令（markdown 文件：可选 frontmatter + 模板正文）
pub struct CustomCommand {
    pub name: String,
    pub desc: String,
    pub template: String,
}

/// 自定义命令目录：项目级 + 用户级（同名时项目级优先——离任务更近的定义赢）
fn custom_command_dirs() -> Vec<std::path::PathBuf> {
    let mut dirs = vec![std::env::current_dir().unwrap_or_default().join(".wem").join("commands")];
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .map(std::path::PathBuf::from)
        .unwrap_or_default();
    dirs.push(home.join(".wem").join("commands"));
    dirs
}

/// 解析一个命令文件：frontmatter（description / argument-hint）+ 正文模板。
/// name = 文件名去扩展；正文空返回 None（空模板命令无意义）。
fn parse_custom_command(path: &std::path::Path) -> Option<CustomCommand> {
    let raw = std::fs::read_to_string(path).ok()?;
    // Windows 编辑器默认 CRLF：统一 LF，否则 frontmatter 首行 "---\r\n" 匹配不上，
    // 整块 frontmatter 会被当正文发给模型
    let raw = raw.replace("\r\n", "\n");
    let name = path.file_stem()?.to_string_lossy().into_owned();
    let (front, body) = match raw.strip_prefix("---\n") {
        Some(rest) => match rest.find("\n---") {
            Some(end) => (&rest[..end], rest[end + 4..].trim_start_matches('\n').to_string()),
            None => ("", raw.clone()),
        },
        None => ("", raw.clone()),
    };
    if body.trim().is_empty() {
        return None;
    }
    // frontmatter 只支持单行 key: value（description / argument-hint 两个键够用，
    // 不引 yaml 依赖）
    let mut desc = String::new();
    for line in front.lines() {
        if let Some(v) = line.strip_prefix("description:") {
            desc = v.trim().to_string();
        }
    }
    Some(CustomCommand { name: format!("/{name}"), desc, template: body })
}

/// 读全部自定义命令（项目级覆盖用户级同名；目录不存在 = 空贡献）
pub fn load_custom_commands() -> Vec<CustomCommand> {
    let mut out: Vec<CustomCommand> = Vec::new();
    for dir in custom_command_dirs().into_iter().rev() {
        // 用户级先入列（rev 后项目级后入，同名列内去重保留后者 = 项目级优先）
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "md")
                && let Some(cmd) = parse_custom_command(&path) {
                    out.retain(|c| c.name != cmd.name);
                    out.push(cmd);
                }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_frontmatter_and_body() {
        let dir = std::env::temp_dir().join("wem_cmd_test");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("review.md");
        std::fs::write(&p, "---\ndescription: 审查改动\n---\n请审查 $ARGUMENTS").unwrap();
        let c = parse_custom_command(&p).unwrap();
        assert_eq!(c.name, "/review");
        assert_eq!(c.desc, "审查改动");
        assert_eq!(c.template, "请审查 $ARGUMENTS");

        // 无 frontmatter
        std::fs::write(&p, "直接正文").unwrap();
        let c = parse_custom_command(&p).unwrap();
        assert_eq!(c.desc, "");
        assert_eq!(c.template, "直接正文");

        // CRLF 行尾（Windows 编辑器默认）：frontmatter 照常识别，正文不带 \r
        std::fs::write(&p, "---\r\ndescription: 审查改动\r\n---\r\n请审查 $ARGUMENTS").unwrap();
        let c = parse_custom_command(&p).unwrap();
        assert_eq!(c.desc, "审查改动");
        assert_eq!(c.template, "请审查 $ARGUMENTS");

        // 空正文：不成为命令
        std::fs::write(&p, "---\ndescription: x\n---\n").unwrap();
        assert!(parse_custom_command(&p).is_none());
    }
}
