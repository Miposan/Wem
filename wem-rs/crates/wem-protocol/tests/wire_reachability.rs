//! 可达性：两个面各按自己的判据算传递闭包，塞错面的类型当场红。
//!
//! - src/wire/（报文形状）：每个 pub struct / enum 都得能回答「daemon 的哪个 RPC
//!   方法或通知带它出线」。入口都是既有事实，不另立一份清单：gen-ts 的导出表
//!   （Web / VSCode 用得上的那一份）与下面 WIRE_ROOTS 那几条 Web / VSCode 用不到、
//!   但客户端确实收发的形状。
//! - src/settings/（配置文件形状）：每个 pub struct / enum 都得能回答「前端表单
//!   在 agent.config.read 交回的原文里读到它、在 agent.config.write 收下的原文里
//!   写下它」。入口是配置文件形状的根 Config——两个方法交回和收下的就是整份
//!   wem.json（打码只换值，不换形状）。
//!
//! 两边用的是同一套判定：沿类型引用（字段、变体、泛型参数）走传递闭包，走到的一
//! 切都算够得着。放进 src/wire/ 却只从配置文件够得着（或者哪边都够不着）就是错面。

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

/// gen-ts 的导出表就是「前端要的类型」的既有定义。测试直接读它，免得再抄一遍。
const GEN_TS: &str = include_str!("../src/bin/gen-ts.rs");

/// gen-ts 不导出、但确实出线的入口：只有终端与运行时用得到的 RPC 形状。
/// 每一行标着带它出线的方法——这就是「哪个方法带它出线」的答案。
const WIRE_ROOTS: &[(&str, &str)] = &[
    (
        "Ack",
        "做完了的回执：session.send / session.abort / sessions.set_model 等一批方法的返回",
    ),
    (
        "AgentConfigSummary",
        "agent.config.write 的返回（写完之后的默认模型与供应商数）",
    ),
    ("AudioStatus", "audio.status 的返回"),
    (
        "AudioConfigSummary",
        "audio.config.write 的返回（写完之后的供应商数与当前后端）",
    ),
    ("ApprovalDecision", "session.resolve_permission 的参数"),
    ("BuiltinCommand", "session.commands 的行"),
    ("CommandList", "session.commands 的返回"),
    ("CreateSessionRequest", "sessions.create 的参数"),
    ("DequeuedInput", "session.dequeue 的返回"),
    ("FolderInfo", "folder.info 的返回"),
    ("FolderList", "folders.list 的返回"),
    ("FolderSummary", "folders.list 的行"),
    ("PermissionSnapshot", "session.permissions 的返回"),
    ("QuestionReply", "session.resolve_question 的参数"),
    ("RewindOutcome", "session.rewind 的返回"),
    ("RewindPointsResponse", "session.rewind_points 的返回"),
    ("ServerInfo", "server.info 的返回"),
    ("SessionFiles", "session.list_files 的返回"),
    ("SessionSearch", "session.search 的返回"),
    ("SessionSnapshots", "session.snapshots 的返回"),
    ("SessionSummary", "sessions.list 的行"),
    ("StatsSnapshot", "agent.stats 的返回"),
    ("TaskStopped", "session.task_terminate 的返回"),
    ("TranscribeParams", "audio.transcribe 的参数"),
    ("TranscribeResponse", "audio.transcribe 的返回"),
    (
        "UnsubscribeAck",
        "session.unsubscribe / agent.unsubscribe 的返回",
    ),
    ("UserContext", "session.update_context 的参数"),
    ("WorkspacesCloseParams", "workspaces.close 的参数"),
    ("WorkspacesListResult", "workspaces.list 的返回"),
    (
        "WorkspacesOpenParams",
        "workspaces.open / workspaces.init 的参数",
    ),
    (
        "WorkspacesOpenResult",
        "workspaces.open / workspaces.init 的返回",
    ),
];

/// 配置文件形状的入口只有一条：整份 wem.json 的根。agent.config.read 交回的是它
/// 渲染出来的原文，agent.config.write 收下的也是它——一个形状，两个方向
const SETTINGS_ROOTS: &[(&str, &str)] = &[(
    "Config",
    "agent.config.read 的返回 / agent.config.write 的参数，都是整份 wem.json 的形状",
)];

/// 白名单只允许两类，每条各带一句理由。它挡的是「类型自己不上线、但属于协议层
/// 机制的一部分」这一种情况；有任何一条说不清理由，就该把类型搬走而不是加进来。
///
/// - 错误类型：出线的是被翻译成 RPC 错误码的那句话，枚举本身留在本地
/// - jsonrpc 信封：每个报文都套在信封里，信封自己不被哪个方法「携带」
const WHITELIST: &[(&str, &str)] = &[
    (
        "AudioError",
        "错误类型：daemon 在 api/methods/audio.rs 把它译成 AppError 出线，枚举不序列化",
    ),
    (
        "Id",
        "jsonrpc 信封：请求与回包的会话编号，随信封走而不被某个方法携带",
    ),
    (
        "NotificationRef",
        "jsonrpc 信封：通知的序列化外壳（daemon 用它推 agent.event）",
    ),
    ("Request", "jsonrpc 信封：客户端到服务端的调用外壳"),
    ("Response", "jsonrpc 信封：服务端回包外壳"),
    ("RpcError", "jsonrpc 信封：回包里的错误段"),
];

/// 类型属于哪个面，由它所在的目录决定（src/wire/ 或 src/settings/）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Face {
    Wire,
    Settings,
}

/// 一个类型的一次声明：名字，加上它声明体里的那段文本。
struct Definition {
    name: String,
    body: String,
}

#[test]
fn every_public_type_is_carried_by_its_own_face() {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut definitions = Vec::new();
    let mut faces = Vec::new();
    let mut declared_in = BTreeMap::new();
    for file in rust_sources(&manifest.join("src")) {
        let source = std::fs::read_to_string(&file).expect("读源码");
        let shown = file
            .strip_prefix(&manifest)
            .unwrap_or(&file)
            .display()
            .to_string();
        let face = face_of(&shown);
        for definition in definitions_of(&source) {
            declared_in.insert(definition.name.clone(), shown.clone());
            definitions.push(definition);
            faces.push(face);
        }
    }
    let names: BTreeSet<String> = definitions.iter().map(|d| d.name.clone()).collect();

    // 类型引用图：声明体里出现的、本 crate 也定义了的类型名
    let mut edges: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for definition in &definitions {
        let mut targets = Vec::new();
        for referenced in identifiers(&definition.body) {
            if referenced != definition.name
                && let Some(known) = names.get(&referenced)
            {
                targets.push(known.as_str());
            }
        }
        edges.insert(definition.name.as_str(), targets);
    }

    let declared_settings: BTreeSet<&str> = definitions
        .iter()
        .zip(&faces)
        .filter(|(_, face)| **face == Some(Face::Settings))
        .map(|(definition, _)| definition.name.as_str())
        .collect();
    // gen-ts 也导出设置表单要用的形状（McpServerConfig）：那一份属于 settings 面，
    // 从 wire 的入口表里剔掉，否则它搬进 src/wire/ 也能蒙混过关
    let mut wire_roots: Vec<&str> = generated_roots()
        .into_iter()
        .filter(|name| !declared_settings.contains(name))
        .collect();
    wire_roots.extend(WIRE_ROOTS.iter().map(|(name, _)| *name));
    let settings_roots: Vec<&str> = SETTINGS_ROOTS.iter().map(|(name, _)| *name).collect();

    // 扫描或入口解析失灵时，下面的断言会「一片绿」——先钉住两边都不是空的
    let wire_declared = faces
        .iter()
        .filter(|face| **face == Some(Face::Wire))
        .count();
    let settings_declared = declared_settings.len();
    assert!(
        !definitions.is_empty()
            && !wire_roots.is_empty()
            && !settings_roots.is_empty()
            && wire_declared > 0
            && settings_declared > 0,
        "没扫到任何类型或入口（wire {wire_declared} 个、settings {settings_declared} 个），这条测试失去意义"
    );
    // 入口点写错了（改名、搬走）也要报出来，否则闭包会静默缩小
    for roots in [&wire_roots, &settings_roots] {
        let unknown_roots: Vec<&&str> = roots
            .iter()
            .filter(|root| {
                !names.contains(**root)
                    && !(GEN_TS.contains(&format!("::{root}>"))
                        || GEN_TS.contains(&format!("<{root}>")))
            })
            .collect();
        assert!(
            unknown_roots.is_empty(),
            "这些入口点在本 crate 里找不到同名类型（入口清单或类型名过期了）：{unknown_roots:?}"
        );
    }

    let reached_wire = reach(&wire_roots, &names, &edges);
    let reached_settings = reach(&settings_roots, &names, &edges);

    let whitelisted: BTreeSet<&str> = WHITELIST.iter().map(|(name, _)| *name).collect();
    for (name, reason) in WHITELIST {
        assert!(
            names.contains(*name),
            "白名单里的 {name} 已经不在 crate 里了（理由：{reason}），删掉这一条"
        );
        assert!(
            !reached_wire.contains(*name),
            "白名单里的 {name} 现在可达了，从白名单删掉"
        );
    }

    let stray: Vec<String> = definitions
        .iter()
        .zip(&faces)
        .filter_map(|(definition, face)| {
            let name = definition.name.as_str();
            let place = &declared_in[&definition.name];
            let why = match face {
                Some(Face::Wire) if !reached_wire.contains(name) => {
                    let hint = if reached_settings.contains(name) {
                        "（它只从配置文件够得着：属于 settings，搬去 src/settings/）"
                    } else {
                        "（答不上哪个方法带它出线）"
                    };
                    format!("src/wire 的类型{hint}")
                }
                Some(Face::Settings) if !reached_settings.contains(name) => {
                    let hint = if reached_wire.contains(name) {
                        "（它出线：属于 wire，搬去 src/wire/）"
                    } else {
                        "（agent.config.read / write 的原文里没有它）"
                    };
                    format!("src/settings 的类型{hint}")
                }
                Some(_) => return None,
                None => "不在 src/wire/ 也不在 src/settings/（先决定它属于哪一面）".to_string(),
            };
            if *face == Some(Face::Wire) && whitelisted.contains(name) {
                return None;
            }
            Some(format!("  {name} ({place})：{why}"))
        })
        .collect();
    assert!(
        stray.is_empty(),
        "每个类型都得说清自己属于哪一面、被哪一组入口够得着。这些没有：\n{}",
        stray.join("\n")
    );
}

/// 从入口出发沿引用图走，走到的一切都算够得着
fn reach<'a>(
    roots: &[&'a str],
    names: &BTreeSet<String>,
    edges: &BTreeMap<&'a str, Vec<&'a str>>,
) -> BTreeSet<&'a str> {
    let mut reached = BTreeSet::new();
    let mut queue: VecDeque<&str> = roots
        .iter()
        .copied()
        .filter(|root| names.contains(*root))
        .collect();
    while let Some(name) = queue.pop_front() {
        if !reached.insert(name) {
            continue;
        }
        queue.extend(edges.get(name).into_iter().flatten().copied());
    }
    reached
}

/// 文件落在哪个面（src/wire/ 或 src/settings/）
fn face_of(shown: &str) -> Option<Face> {
    let path = shown.replace('\\', "/");
    if path.starts_with("src/wire/") {
        Some(Face::Wire)
    } else if path.starts_with("src/settings/") {
        Some(Face::Settings)
    } else {
        None
    }
}

/// 源码目录下所有 .rs（跳过 src/bin：那是生成器，不是接口对象本体）
fn rust_sources(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).expect("读目录") {
            let path = entry.expect("目录项").path();
            if path.is_dir() {
                if path.file_name().and_then(|name| name.to_str()) != Some("bin") {
                    pending.push(path);
                }
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// 行首的 pub struct / pub enum 声明，连同它花括号里的那段文本
fn definitions_of(source: &str) -> Vec<Definition> {
    let source = strip_comments(source);
    let mut definitions = Vec::new();
    let mut offset = 0;
    for line in source.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let rest = trimmed
            .strip_prefix("pub struct ")
            .or_else(|| trimmed.strip_prefix("pub enum "));
        if let Some(rest) = rest {
            let name: String = rest
                .chars()
                .take_while(|ch| ch.is_alphanumeric() || *ch == '_')
                .collect();
            definitions.push(Definition {
                name,
                body: block(&source[offset..]),
            });
        }
        offset += line.len();
    }
    definitions
}

/// 声明之后被花括号围起来的那一段；元组形态（没有花括号）退化成到分号为止
fn block(text: &str) -> String {
    let open = text.find('{');
    let semi = text.find(';');
    let Some(open) = open.filter(|open| semi.is_none_or(|semi| *open < semi)) else {
        return text.split(';').next().unwrap_or_default().to_string();
    };
    let mut depth = 0usize;
    for (index, ch) in text[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return text[open..open + index + 1].to_string();
                }
            }
            _ => {}
        }
    }
    text[open..].to_string()
}

/// 去掉行注释：注释里提到的类型名不算引用
fn strip_comments(source: &str) -> String {
    source
        .lines()
        .map(|line| match line.find("//") {
            Some(index) => &line[..index],
            None => line,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 文本里首字母大写的标识符（类型名的形状）
fn identifiers(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let flush = |current: &mut String, out: &mut Vec<String>| {
        if current.starts_with(|ch: char| ch.is_ascii_uppercase()) {
            out.push(std::mem::take(current));
        } else {
            current.clear();
        }
    };
    for ch in text.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            current.push(ch);
        } else {
            flush(&mut current, &mut out);
        }
    }
    flush(&mut current, &mut out);
    out
}

/// gen-ts 导出表里的类型名（`export::<wem_protocol::agent::context::ContextSnapshot>`
/// 取最后一段路径）。
fn generated_roots() -> Vec<&'static str> {
    let mut roots = Vec::new();
    let mut rest = GEN_TS;
    while let Some(offset) = rest.find("export::<") {
        let after = &rest[offset + "export::<".len()..];
        let Some(end) = after.find('>') else {
            break;
        };
        let path = &after[..end];
        let name = path.rsplit("::").next().unwrap_or(path).trim();
        roots.push(name);
        rest = &after[end..];
    }
    roots
}
