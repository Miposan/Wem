//! Slash 命令分派
//!
//! 所有方法都是 impl App 的扩展。通过子 struct 访问字段。

use crate::app::root::agent_comm::Outgoing;
use crate::app::{App, ChatEntry};

/// Slash 命令描述条目——类型与常量来自 wem-protocol::commands（单一来源：
/// TUI / Web / VSCode 共用一份清单，增删只改协议层）
pub type SlashCommand = wem_protocol::wire::commands::BuiltinCommand;

/// 内置命令表（协议层单一来源）
pub const COMMANDS: &[SlashCommand] = wem_protocol::wire::commands::BUILTIN_COMMANDS;

/// 补全候选（内置 + 自定义统一后的展示单元）
pub struct CmdCandidate {
    pub name: String,
    pub desc: String,
    /// 历史使用次数（排序用，不渲染）
    pub uses: u64,
}

impl App {
    /// 命令补全候选（内置 + 自定义合并；按使用频率降序——常用命令浮在
    /// 最前，没记过的保持表序；刷新在按键侧 refresh_custom_commands）
    pub fn cmd_candidates(&self) -> Vec<CmdCandidate> {
        // 运行中也给候选：回车对「/」开头一律执行命令（见 submit_input），
        // 不该出现「命令能执行、却看不见候选」——此前这里卡了 Idle 判断，
        // 于是 running 时敲 / 没有任何补全
        if !self.input.text.starts_with('/') {
            return Vec::new();
        }
        if self.input.text.contains(' ') {
            return Vec::new();
        }
        let prefix = self.input.text.as_str();
        let mut cands: Vec<CmdCandidate> = COMMANDS
            .iter()
            .map(|c| (c.name, c.desc))
            .chain(
                self.custom_commands
                    .iter()
                    .map(|c| (c.name.as_str(), c.desc.as_str())),
            )
            .filter(|(n, _)| n.starts_with(prefix))
            .map(|(n, d)| CmdCandidate {
                name: n.to_string(),
                desc: d.to_string(),
                uses: 0,
            })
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
        let Some(name) = cmd.split_whitespace().next() else {
            return;
        };
        *self.command_stats.entry(name.to_string()).or_insert(0) += 1;
        self.save_state();
    }

    /// 自定义命令刷新（命令输入期间每次按键检查；mtime 签名一致时零读盘，
    /// 改完命令文件下一次按键即生效）
    pub(crate) fn refresh_custom_commands(&mut self) {
        let mut sig: Vec<(std::path::PathBuf, Option<std::time::SystemTime>)> = Vec::new();
        for dir in custom_command_dirs(&self.env.working_dir) {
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
        self.custom_commands = load_custom_commands(&self.env.working_dir);
    }

    /// Tab 补全：单候选直接补全；多候选补全到当前选中项
    pub(crate) fn complete_command(&mut self) {
        let cands: Vec<String> = self
            .cmd_candidates()
            .iter()
            .map(|c| c.name.clone())
            .collect();
        match cands.len() {
            0 => {}
            1 => {
                self.input.text = format!("{} ", cands[0]);
                self.input.cursor = self.input.text.len();
            }
            _ => {
                let chosen = cands[self.input.cmd_selected.min(cands.len() - 1)].clone();
                if self.input.text.trim() != chosen {
                    self.input.text = format!("{} ", chosen);
                    self.input.cursor = self.input.text.len();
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
        // 「未落定不许换会话」的守卫下沉到各分支自己：此前是一张手写名单 +
        // 一处 pre-check，新增改历史的命令漏改名单就能绕过守卫（数据丢失级）
        self.record_command_use(cmd);
        match cmd {
            "/quit" | "/exit" => self.running = false,
            // /help 与 ? 键共用帮助浮层（按键速查 + 命令列表）
            "/help" => self.open_help_overlay(),
            "/clear" => {
                if self.refuse_session_change() {
                    return;
                }
                // 本地先清（界面即时响应），服务端清空由 tick 发 RPC——两边都清
                // 才算真的清空：只清本地会让「界面空了、恢复后又全回来」，服务端
                // 不清则这一轮请求还带着旧历史
                self.main.chat.clear();
                self.main.scroll.auto_follow = true;
                self.request_clear_session();
            }
            "/new" => {
                if self.refuse_session_change() {
                    return;
                }
                self.request_new_session();
            }
            "/sessions" => {
                if self.refuse_session_change() {
                    return;
                }
                self.return_to_landing();
            }
            // 无参弹模型选择浮层（↑↓ 选、Enter 切换）
            "/model" => self.open_model_picker(),
            // 把当前会话模型写为全局默认（wem.json default_model）——
            // /model 是会话级覆盖，这条才是「一次设置，所有新会话都用它」
            "/model default" => self.request_default_model(),
            // 模型配置表单（懒打开：tick 异步拉 agent.config.read）
            "/config" => self.request_open_config_form(),
            cmd if cmd.starts_with("/model ") => {
                let name = arg_of(cmd, "/model ").trim().to_string();
                if name.is_empty() {
                    let models = self.agent.models.clone();
                    // 回显点名目标：观察子 agent 时 /model 只作用于它，读到
                    // 的却是一个光秃秃的模型名容易以为改的是会话模型
                    let target = match &self.units.observe {
                        crate::app::ObserveTarget::Sub(id) => {
                            format!("子 agent {}", self.units.agent_label(id))
                        }
                        _ => "主 agent".to_string(),
                    };
                    let current = self.viewpoint_model().unwrap_or_else(|| "…".to_string());
                    self.main.chat.push_entry(ChatEntry::SystemInfo {
                        text: format!(
                            "{target} 的模型: {current}\n可用: {}\n设为全局默认（新会话生效）：/model default",
                            models.join(", ")
                        ),
                    });
                } else if self.agent.models.iter().any(|m| m == &name) {
                    self.request_session_model(name);
                } else {
                    self.main.chat.push_entry(ChatEntry::Error {
                        text: format!("模型 '{name}' 未注册（/model 查看可用）"),
                    });
                }
            }
            "/theme" => {
                let names = crate::ui::base::theme::Theme::names();
                let current = crate::ui::base::theme::current_name();
                let list: Vec<String> = names
                    .iter()
                    .map(|n| {
                        if *n == current {
                            format!("● {n}")
                        } else {
                            format!("  {n}")
                        }
                    })
                    .collect();
                self.main.chat.push_entry(ChatEntry::SystemInfo {
                    text: format!(
                        "Theme: {current}\n切换（/theme <名称>）:\n{}",
                        list.join("\n")
                    ),
                });
            }
            cmd if cmd.starts_with("/theme ") => {
                let name = arg_of(cmd, "/theme ").trim().to_string();
                // 名字先对内置表校验：未命中报错并保持当前（此前静默回退
                // fresh 还回显「已切换」）；成功才落偏好——退出时写回
                // tui-state，否则下次启动被打回旧主题
                if !crate::ui::base::theme::Theme::names().contains(&name.as_str()) {
                    self.main.chat.push_entry(ChatEntry::SystemInfo {
                        text: format!(
                            "未知主题「{name}」，可选：{}",
                            crate::ui::base::theme::Theme::names().join(" / ")
                        ),
                    });
                } else {
                    crate::ui::base::theme::set(crate::ui::base::theme::Theme::from_name(&name));
                    let applied = crate::ui::base::theme::current_name();
                    self.env.theme_name = applied.clone();
                    self.save_state();
                    self.main.chat.push_entry(ChatEntry::SystemInfo {
                        text: format!("配色已切换 → {applied}"),
                    });
                }
            }
            "/cost" => {
                let last = match self.env.last_request {
                    Some(r) => format!(
                        "\n上一轮 — 输入 {}（缓存 {}）· 输出 {}",
                        r.input, r.cached, r.output
                    ),
                    None => String::new(),
                };
                self.main.chat.push_entry(ChatEntry::SystemInfo {
                    text: format!(
                        "Tokens — 输入 {} · 输出 {}{last}",
                        self.env.total_input_tokens, self.env.total_output_tokens
                    ),
                });
            }
            "/history" => {
                self.main.chat.push_entry(ChatEntry::SystemInfo {
                    text: format!("{} entries", self.main.chat.entries.len()),
                });
            }
            "/stats" => self.request_stats(),
            "/context" => self.request_context(),
            "/status" => {
                // 会话状态汇总（数据全在 env：模型/上下文/token/git，纯同步展示）
                // 占用率与状态栏芯片同源（EnvInfo::context_percent），不各算一遍
                let ctx = if let Some(pct) = self.env.context_percent() {
                    let compact_tag = match self.env.compact {
                        wem_protocol::wire::agent::context::CompactStatus::Running => {
                            "（后台压缩中）"
                        }
                        wem_protocol::wire::agent::context::CompactStatus::Pending => {
                            "（压缩待应用）"
                        }
                        wem_protocol::wire::agent::context::CompactStatus::Idle => "",
                    };
                    format!(
                        "{} / {} ({}%){}",
                        self.env.context_used, self.env.context_max, pct, compact_tag
                    )
                } else {
                    "-".to_string()
                };
                let branch = self.env.git_branch.clone().unwrap_or_else(|| "-".into());
                // 缓存命中率（累计命中 / 累计输入）：命中率是省钱信号，
                // 与状态栏的 cache 芯片同源。输入总数上一行 tokens 已给过，
                // 这里只补命中量，不重复
                let cache = match self.env.cache_hit_percent() {
                    Some(pct) => {
                        format!("{pct}%（命中 {}）", self.env.total_cached_input_tokens)
                    }
                    None => "-".to_string(),
                };
                // 按来源分账：「上下文被什么吃掉了」（降序，占比 ≥1% 才显示）
                let breakdown = if self.env.by_kind.is_empty() {
                    String::new()
                } else {
                    let total = self.env.by_kind.iter().map(|(_, v)| v).sum::<u32>().max(1);
                    let parts: Vec<String> = self
                        .env
                        .by_kind
                        .iter()
                        .filter(|(_, v)| *v * 100 / total >= 1)
                        .map(|(s, v)| format!("{} {}", s, v))
                        .collect();
                    format!("\nbreakdown  {}", parts.join(" · "))
                };
                // 单次请求的账：累计值回答「会话花了多少」，这一行回答
                // 「这一轮花了多少、缓存省了多少」——降本优化要的是后者
                let last_request = match self.env.last_request {
                    Some(r) => format!(
                        "\nrequest  in {} (cache {}) · out {}",
                        r.input, r.cached, r.output
                    ),
                    None => String::new(),
                };
                self.main.chat.push_entry(ChatEntry::SystemInfo {
                    text: format!(
                        "folder  {}
session     {}
model    {}
context  {}
tokens   in {} · out {}
cache    {}
git      {} · {} dirty
entries  {}{}{}",
                        self.env.folder_name.clone(),
                        self.agent.session_id,
                        self.env.model,
                        ctx,
                        self.env.total_input_tokens,
                        self.env.total_output_tokens,
                        cache,
                        branch,
                        self.env.git_dirty,
                        self.main.chat.entries.len(),
                        breakdown,
                        last_request,
                    ),
                });
            }
            "/compact" => self.request_compact(),
            "/permissions" => self.request_permissions(),
            "/rewind" => {
                if self.refuse_session_change() {
                    return;
                }
                self.request_rewind_picker();
            }
            _ if cmd.starts_with("/search ") => {
                let query = arg_of(cmd, "/search ").trim().to_string();
                if !query.is_empty() {
                    self.request_search(query);
                }
            }
            "/search" => {
                self.main.chat.push_entry(ChatEntry::SystemInfo {
                    text: "用法：/search <关键词>（在本会话历史里检索）".into(),
                });
            }
            "/diff" => self.request_diff(),
            "/init" => {
                // 学 Claude Code /init：让 agent 分析文件夹生成 AGENTS.md（走普通消息链路，
                // 工具/权限/上下文全套享受；已存在则先读再改进）
                self.request_outgoing(Outgoing::to_main(
                    "Analyze this codebase and create an AGENTS.md file at the working directory root. \
                     It should briefly cover: (1) build and test commands, (2) architecture overview \
                     (key modules and how they connect), (3) code conventions worth following. \
                     If AGENTS.md already exists, read it first and improve it in place. \
                     Keep it under 60 lines — concise, factual, no filler."
                        .into(),
                ));
            }
            _ => {
                // 自定义斜杠命令（.wem/commands/*.md）：模板展开 $ARGUMENTS 后走消息链路
                if let Some(text) = self.try_custom_command(cmd) {
                    self.main
                        .chat
                        .push_entry(ChatEntry::UserMessage { text: text.clone() });
                    self.input.history.push(text.clone());
                    self.input.history_index = 0;
                    self.phase = crate::app::AppPhase::Thinking;
                    self.main.chat.streaming_text.clear();
                    self.main.chat.streaming_thinking.clear();
                    self.main.scroll.auto_follow = true;
                    self.request_outgoing(Outgoing::to_main(text));
                } else {
                    self.main.chat.push_entry(ChatEntry::Error {
                        text: format!("未知命令：{cmd}"),
                    });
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

/// 带参数命令的参数部分。调用点的 match 守卫已判过同一个前缀字面量，所以这里
/// 一定有词：用 strip_prefix 取而不是 cmd[7..] 那种把前缀长度写死在调用点的
/// 字节偏移（前缀一改就静默切到错位置，中文参数还可能切在多字节字符中间）
fn arg_of<'a>(cmd: &'a str, prefix: &str) -> &'a str {
    // 无前缀时退化成空参数（守卫保证不会走到），不 panic
    cmd.strip_prefix(prefix).unwrap_or_default()
}

// ─── 自定义命令（.wem/commands）───────────────────────────────

/// 自定义斜杠命令（markdown 文件：可选 frontmatter + 模板正文）
pub struct CustomCommand {
    pub name: String,
    pub desc: String,
    pub template: String,
}

/// 自定义命令目录：文件夹级 + 用户级（同名时文件夹级优先——离任务更近的定义赢）。
/// 文件夹级目录基于会话工作目录（-C 换文件夹时跟着走，不认进程 cwd）；
/// 用户级走 paths::data_root（认 WEM_DATA_ROOT 与 dev 根，不再手拼 ~/.wem）
fn custom_command_dirs(working_dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    vec![
        working_dir.join(".wem").join("commands"),
        wem_layout::data_root().join("commands"),
    ]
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
            Some(end) => (
                &rest[..end],
                rest[end + 4..].trim_start_matches('\n').to_string(),
            ),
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
    Some(CustomCommand {
        name: format!("/{name}"),
        desc,
        template: body,
    })
}

/// 读全部自定义命令（文件夹级覆盖用户级同名；目录不存在 = 空贡献）。
/// working_dir = 会话工作目录（文件夹级命令的锚点）
pub fn load_custom_commands(working_dir: &std::path::Path) -> Vec<CustomCommand> {
    let mut out: Vec<CustomCommand> = Vec::new();
    for dir in custom_command_dirs(working_dir).into_iter().rev() {
        // 用户级先入列（rev 后文件夹级后入，同名列内去重保留后者 = 文件夹级优先）
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "md")
                && let Some(cmd) = parse_custom_command(&path)
            {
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

    /// 运行中敲 / 也要给候选：回车对「/」开头一律执行命令（见 submit_input），
    /// 候选缺席就成了「看不见菜单的盲执行」
    #[tokio::test]
    async fn completion_lists_commands_while_running() {
        let mut app = crate::test_support::test_app().await;
        app.phase = crate::app::AppPhase::Streaming;
        app.input.text = "/mo".into();
        app.input.cursor = app.input.text.len();
        let cands = app.cmd_candidates();
        assert!(!cands.is_empty(), "运行中也应有命令候选");
        assert!(
            cands.iter().any(|c| c.name.starts_with("/mo")),
            "按前缀过滤: {:?}",
            cands.iter().map(|c| c.name.as_str()).collect::<Vec<_>>()
        );
    }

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
        std::fs::write(
            &p,
            "---\r\ndescription: 审查改动\r\n---\r\n请审查 $ARGUMENTS",
        )
        .unwrap();
        let c = parse_custom_command(&p).unwrap();
        assert_eq!(c.desc, "审查改动");
        assert_eq!(c.template, "请审查 $ARGUMENTS");

        // 空正文：不成为命令
        std::fs::write(&p, "---\ndescription: x\n---\n").unwrap();
        assert!(parse_custom_command(&p).is_none());
    }

    /// /model 两条语义分流：/model <名> 切当前会话；/model default 设为
    /// 全局默认（写 wem.json），二者不串
    #[tokio::test]
    async fn model_command_routes_session_vs_global() {
        use crate::app::async_ops::BackendCommand;

        let mut app = crate::test_support::test_app().await;
        app.handle_slash_command("/model test");
        assert!(
            matches!(
                app.drain_backend_commands().pop().map(|command| command.command),
                Some(BackendCommand::SetModel { model, .. }) if model == "test"
            ),
            "切会话应提交会话模型命令"
        );

        app.handle_slash_command("/model default");
        assert!(
            matches!(
                app.drain_backend_commands()
                    .pop()
                    .map(|command| command.command),
                Some(BackendCommand::SetDefaultModel { .. })
            ),
            "设默认应提交全局配置命令"
        );
    }

    /// 带参数命令的参数取法与「前缀长度」脱钩：参数是中文（多字节）也整段取到，
    /// 不再依赖 cmd[7..] 这类把 "/model ".len() 写死的偏移
    #[tokio::test]
    async fn command_args_survive_multibyte_prefixes() {
        use crate::app::async_ops::BackendCommand;

        assert_eq!(arg_of("/model gpt-4o", "/model "), "gpt-4o");
        assert_eq!(arg_of("/search 关键词", "/search "), "关键词");

        let mut app = crate::test_support::test_app().await;
        app.handle_slash_command("/search 关键词");
        assert!(
            matches!(
                app.drain_backend_commands().pop().map(|command| command.command),
                Some(BackendCommand::Search { query, .. }) if query == "关键词"
            ),
            "中文关键词应原样传给检索命令"
        );
    }

    /// /status 与 /cost 的单次请求账：能看到「上一轮花了多少、缓存省了多少」
    #[tokio::test]
    async fn cost_and_status_show_last_request_usage() {
        use crate::app::ChatEntry;

        let text_of = |app: &crate::app::App| -> String {
            app.main
                .chat
                .entries
                .iter()
                .rev()
                .find_map(|entry| match entry {
                    ChatEntry::SystemInfo { text } => Some(text.clone()),
                    _ => None,
                })
                .expect("应推入一条系统信息")
        };

        let mut app = crate::test_support::test_app().await;
        // 还没有请求：不显示这一行
        app.handle_slash_command("/status");
        assert!(!text_of(&app).contains("request"), "无请求时不显示单次账");

        app.env.record_request(12_345, 10_000, 678);
        app.handle_slash_command("/status");
        assert!(
            text_of(&app).contains("request  in 12345 (cache 10000) · out 678"),
            "/status 应显示上一轮请求: {}",
            text_of(&app)
        );
        app.handle_slash_command("/cost");
        assert!(
            text_of(&app).contains("上一轮 — 输入 12345（缓存 10000）· 输出 678"),
            "/cost 应显示上一轮请求: {}",
            text_of(&app)
        );
    }

    /// /status 的上下文占用率与状态栏芯片同源（EnvInfo::context_percent）：
    /// 窗口未知显示「-」，否则就是这一处算出来的百分比
    #[tokio::test]
    async fn status_shares_the_single_context_percent() {
        use crate::app::ChatEntry;

        let text_of = |app: &crate::app::App| -> String {
            app.main
                .chat
                .entries
                .iter()
                .rev()
                .find_map(|entry| match entry {
                    ChatEntry::SystemInfo { text } => Some(text.clone()),
                    _ => None,
                })
                .expect("应推入一条系统信息")
        };

        let mut app = crate::test_support::test_app().await;
        app.env.context_max = 0;
        app.handle_slash_command("/status");
        assert!(text_of(&app).contains("context  -"), "窗口未知时显示占位符");

        app.env.context_used = 50_000;
        app.env.context_max = 200_000;
        app.handle_slash_command("/status");
        assert!(
            text_of(&app).contains("50000 / 200000 (25%)"),
            "占用率应来自 context_percent: {}",
            text_of(&app)
        );
    }
}
