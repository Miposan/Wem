//! IDE 上下文集成（抄 Codex ide_context 协议）——让 TUI 感知用户在 VSCode 打开的文件/光标/选区
//!
//! 架构（对齐 Codex 双通道）：
//! - VSCode 扩展监听命名管道 / Unix socket（IPC server），响应 ide-context 请求
//! - wem TUI 每次发消息前 connect 拉取 IDE 上下文，渲染成 markdown 前缀 + delimiter
//!   拼进用户消息（## My request for Wem: 之后才是用户真正请求）
//! - 降级：扩展未运行（连接失败）/超时/协议错误 → 返回 None，不阻塞发消息
//!
//! 帧协议：u32 LE 长度 + JSON（照抄 Codex ide_context/ipc.rs）。

use std::pin::Pin;
use std::task::{Context as TaskContext, Poll};

use wem_protocol::injection::ContextFragment;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::time::{Duration, timeout};

// ─── 数据模型（照抄 Codex tui/src/ide_context.rs 的 JSON shape）──

/// 位置（0-based，与 VSCode 一致）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Position {
    pub line: u32,
    pub character: u32,
}

/// 选区范围
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Range {
    pub start: Position,
    pub end: Position,
}

/// 文件描述
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")] // Codex 返回 fsPath（camelCase）
pub struct FileDescriptor {
    pub label: String,
    pub path: String,
    /// 兼容 Codex ide_context 报文形状保留（协议字段成对解析）；
    /// 当前渲染不消费——渲染只用 label/path
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fs_path: Option<String>,
}

/// 当前激活文件
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")] // activeSelectionContent（camelCase）
pub struct ActiveFile {
    #[serde(flatten)]
    pub descriptor: FileDescriptor,
    pub selection: Range,
    #[serde(default)]
    pub active_selection_content: String,
    /// 同 fs_path：兼容 Codex 报文形状保留（多选区），当前渲染只用主选区
    #[serde(default)]
    pub selections: Vec<Range>,
}

/// IDE 上下文（VSCode 扩展 → agent）
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")] // activeFile / openTabs（camelCase）
pub struct IdeContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_file: Option<ActiveFile>,
    #[serde(default)]
    pub open_tabs: Vec<FileDescriptor>,
}

// ─── 渲染（照抄 Codex ide_context/prompt.rs 格式）────────────

/// 选中文本渲染上限
const MAX_SELECTION_CHARS: usize = 40_000;
/// Open tabs 渲染上限
const MAX_OPEN_TABS: usize = 100;

/// 把 IDE 上下文渲染成 <wem_context source="ide"> 自描述块 + 用户请求。
#[allow(dead_code)] // IDE 集成尚未接线
pub fn render_prompt_context(ctx: &IdeContext, user_request: &str) -> String {
    format!("{}\n\n{}", ctx.render(), user_request)
}

/// IdeContext 实现 ContextFragment：来源 "ide"，正文 = 当前文件/选区/打开的标签。
/// 对标 Codex ContextualUserFragment——XML 标签自描述，消息流可区分、可裁剪。
impl wem_protocol::injection::ContextFragment for IdeContext {
    fn source(&self) -> &'static str {
        "ide"
    }

    fn body(&self) -> String {
        let mut out = String::new();
        if let Some(active) = &self.active_file {
            out.push_str(&format!("active_file: {}\n", active.descriptor.label));
            if !active.active_selection_content.is_empty() {
                out.push_str("active_selection:\n");
                let sel = &active.active_selection_content;
                let shown = if sel.chars().count() > MAX_SELECTION_CHARS {
                    let cut = sel
                        .char_indices()
                        .nth(MAX_SELECTION_CHARS)
                        .map(|(i, _)| i)
                        .unwrap_or(sel.len());
                    format!("{}\n[selection truncated]", &sel[..cut])
                } else {
                    sel.clone()
                };
                out.push_str(&shown);
                out.push('\n');
            } else {
                // 无选中内容：渲染 1-based 行列
                let s = &active.selection.start;
                let e = &active.selection.end;
                out.push_str(&format!(
                    "cursor: {} line {}, column {} to line {}, column {}\n",
                    active.descriptor.path,
                    s.line + 1,
                    s.character + 1,
                    e.line + 1,
                    e.character + 1,
                ));
            }
        }
        if !self.open_tabs.is_empty() {
            out.push_str("open_tabs:\n");
            for tab in self.open_tabs.iter().take(MAX_OPEN_TABS) {
                out.push_str(&format!("- {}\n", tab.label));
            }
            if self.open_tabs.len() > MAX_OPEN_TABS {
                out.push_str(&format!(
                    "[{} open tabs omitted.]\n",
                    self.open_tabs.len() - MAX_OPEN_TABS
                ));
            }
        }
        out
    }
}

// ─── IPC 客户端 ─────────────────────────────────────────────

/// 统一两种连接的 IO 流（Windows 命名管道 / Unix socket）
enum IoStream {
    #[cfg(target_os = "windows")]
    NamedPipe(tokio::net::windows::named_pipe::NamedPipeClient),
    #[cfg(not(target_os = "windows"))]
    Unix(tokio::net::UnixStream),
}

impl AsyncRead for IoStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            #[cfg(target_os = "windows")]
            IoStream::NamedPipe(s) => Pin::new(s).poll_read(cx, buf),
            #[cfg(not(target_os = "windows"))]
            IoStream::Unix(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for IoStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            #[cfg(target_os = "windows")]
            IoStream::NamedPipe(s) => Pin::new(s).poll_write(cx, buf),
            #[cfg(not(target_os = "windows"))]
            IoStream::Unix(s) => Pin::new(s).poll_write(cx, buf),
        }
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            #[cfg(target_os = "windows")]
            IoStream::NamedPipe(s) => Pin::new(s).poll_flush(cx),
            #[cfg(not(target_os = "windows"))]
            IoStream::Unix(s) => Pin::new(s).poll_flush(cx),
        }
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            #[cfg(target_os = "windows")]
            IoStream::NamedPipe(s) => Pin::new(s).poll_shutdown(cx),
            #[cfg(not(target_os = "windows"))]
            IoStream::Unix(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

/// IPC 候选路径（按优先级逐个尝试）：
/// 1. WEM_IDE_IPC_PATH 环境变量（测试 / 自定义）
/// 2. Wem 自己的（~/.wem/ipc/ 或 \\.\pipe\wem-ide-ipc）
/// 3. Codex 的（~/.codex/ipc/ 或 \\.\pipe\codex-ipc）——借道已装的 Codex/ChatGPT 扩展：
///    Codex 的 ide-context IPC 协议是公开的（扩展作为 server 不校验客户端），
///    装了扩展就能直接拉 VSCode 上下文，无需自己写扩展。
fn candidate_paths() -> Vec<String> {
    let mut paths = Vec::new();
    if let Ok(p) = std::env::var("WEM_IDE_IPC_PATH") {
        paths.push(p);
    }
    #[cfg(target_os = "windows")]
    {
        paths.push(r"\\.\pipe\wem-ide-ipc".to_string());
        paths.push(r"\\.\pipe\codex-ipc".to_string()); // 借道 Codex 扩展
    }
    #[cfg(not(target_os = "windows"))]
    {
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
        paths.push(format!("{home}/.wem/ipc/wem-ide-ipc.sock"));
        paths.push(format!("{home}/.codex/ipc/ipc.sock")); // 借道 Codex 扩展
    }
    paths
}

/// 连接指定路径的 IDE IPC 流（各平台各自的实现；扩展未运行 → None）
#[cfg(target_os = "windows")]
async fn connect_stream(path: &str) -> Option<IoStream> {
    use tokio::net::windows::named_pipe::ClientOptions;
    let client = ClientOptions::new().open(path).ok()?;
    Some(IoStream::NamedPipe(client))
}
#[cfg(not(target_os = "windows"))]
async fn connect_stream(path: &str) -> Option<IoStream> {
    let s = tokio::net::UnixStream::connect(path).await.ok()?;
    Some(IoStream::Unix(s))
}

/// 拉取 IDE 上下文。并行探测所有候选路径，取第一个成功；全部失败/超时 → None。
///
/// 并行探测所有候选路径，整批限时 300ms——本地 IPC 的正常响应是毫秒级，
/// 300ms 无响应即可视为没有 IDE（此前单路径 5s：发送消息路径上的 inline
/// await 会把 TUI 主循环按住数秒，注释自称「不阻塞」与事实不符）。
/// 用 JoinSet 零新依赖。
pub async fn fetch_ide_context(workspace_root: &str) -> Option<IdeContext> {
    let mut set = tokio::task::JoinSet::new();
    for path in candidate_paths() {
        let wr = workspace_root.to_string();
        set.spawn(async move {
            timeout(Duration::from_millis(300), fetch_inner(&path, &wr))
                .await
                .ok()
                .flatten()
        });
    }
    // 并行结果谁先返回都行：取第一个成功上下文
    while let Some(res) = set.join_next().await {
        if let Some(ctx) = res.ok().flatten() {
            return Some(ctx);
        }
    }
    None
}

async fn fetch_inner(path: &str, workspace_root: &str) -> Option<IdeContext> {
    let mut stream = connect_stream(path).await?;

    // 请求帧：u32 LE 长度 + JSON
    let request = serde_json::json!({
        "type": "request",
        "requestId": uuid::Uuid::now_v7().to_string(),
        "sourceClientId": "wem-tui",
        "version": 0,
        "method": "ide-context",
        "params": { "workspaceRoot": workspace_root },
    });
    let payload = serde_json::to_vec(&request).ok()?;
    stream
        .write_all(&(payload.len() as u32).to_le_bytes())
        .await
        .ok()?;
    stream.write_all(&payload).await.ok()?;

    // 响应帧：读长度 + JSON
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf).await.ok()?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 || len > 256 * 1024 * 1024 {
        return None;
    }
    let mut resp = vec![0u8; len];
    stream.read_exact(&mut resp).await.ok()?;
    let value: serde_json::Value = serde_json::from_slice(&resp).ok()?;

    value
        .pointer("/result/ideContext")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
}

// ─── 单元测试 ──────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_includes_active_file_and_request() {
        let ctx = IdeContext {
            active_file: Some(ActiveFile {
                descriptor: FileDescriptor {
                    label: "lib.rs".into(),
                    path: "src/lib.rs".into(),
                    fs_path: None,
                },
                selection: Range {
                    start: Position {
                        line: 0,
                        character: 0,
                    },
                    end: Position {
                        line: 2,
                        character: 3,
                    },
                },
                active_selection_content: "selected text".into(),
                selections: vec![],
            }),
            open_tabs: vec![FileDescriptor {
                label: "main.rs".into(),
                path: "src/main.rs".into(),
                fs_path: None,
            }],
        };
        let rendered = ctx.render();
        assert!(
            rendered.contains("<wem_context source=\"ide\">"),
            "应有来源标签"
        );
        assert!(rendered.contains("</wem_context>"), "应有闭合标签");
        assert!(rendered.contains("active_file: lib.rs"), "应有激活文件");
        assert!(rendered.contains("selected text"), "应有选中内容");
        assert!(rendered.contains("open_tabs:"), "应有打开的 tab");
    }

    #[test]
    fn render_uses_line_column_when_no_selection() {
        let ctx = IdeContext {
            active_file: Some(ActiveFile {
                descriptor: FileDescriptor {
                    label: "a.rs".into(),
                    path: "/p/a.rs".into(),
                    fs_path: None,
                },
                selection: Range {
                    start: Position {
                        line: 1,
                        character: 2,
                    },
                    end: Position {
                        line: 3,
                        character: 4,
                    },
                },
                active_selection_content: String::new(), // 无选中内容
                selections: vec![],
            }),
            open_tabs: vec![],
        };
        let rendered = ctx.render();
        assert!(
            rendered.contains("line 2, column 3 to line 4, column 5"),
            "应渲染 1-based 行列: {rendered}"
        );
    }

    #[test]
    fn parses_codex_camelcase_json() {
        // Codex 返回 camelCase（activeFile/activeSelectionContent/openTabs/fsPath）
        let json = serde_json::json!({
            "activeFile": {
                "label": "lib.rs", "path": "src/lib.rs", "fsPath": "/repo/src/lib.rs",
                "selection": { "start": {"line":0,"character":0}, "end": {"line":1,"character":2} },
                "activeSelectionContent": "fn main() {}",
                "selections": []
            },
            "openTabs": [ {"label":"main.rs","path":"src/main.rs","fsPath":"/repo/src/main.rs"} ]
        });
        let ctx: IdeContext = serde_json::from_value(json).expect("应能解析 Codex camelCase");
        let active = ctx.active_file.expect("activeFile 应解析到");
        assert_eq!(active.descriptor.label, "lib.rs");
        assert_eq!(
            active.descriptor.fs_path.as_deref(),
            Some("/repo/src/lib.rs")
        );
        assert_eq!(
            active.active_selection_content, "fn main() {}",
            "选中文字应解析到"
        );
        assert_eq!(ctx.open_tabs.len(), 1);
        assert_eq!(
            ctx.open_tabs[0].fs_path.as_deref(),
            Some("/repo/src/main.rs")
        );
    }

    #[tokio::test]
    async fn fetch_without_server_returns_none() {
        // 无扩展运行：连接失败应快速返回 None（不 panic、不阻塞）
        let ctx = fetch_ide_context("/tmp/nonexistent-workspace").await;
        assert!(ctx.is_none(), "无 server 时返回 None");
    }

    /// 端到端：mock IPC server 响应 ide-context，验证客户端完整拉取链路
    #[cfg(unix)]
    #[tokio::test]
    async fn fetch_roundtrip_with_mock_server() {
        use std::sync::OnceLock;
        // 每个测试进程只 bind 一次（串行测试避免 socket 冲突）
        static SOCK: OnceLock<String> = OnceLock::new();
        let sock = SOCK.get_or_init(|| format!("/tmp/wem-ide-test-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(sock);
        std::env::set_var("WEM_IDE_IPC_PATH", sock);

        // mock server：收 ide-context 请求，回带 activeFile 的响应
        let listener = tokio::net::UnixListener::bind(sock).expect("bind");
        let server = tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut len_buf = [0u8; 4];
                if stream.read_exact(&mut len_buf).await.is_err() {
                    return;
                }
                let len = u32::from_le_bytes(len_buf) as usize;
                let mut req = vec![0u8; len];
                if stream.read_exact(&mut req).await.is_err() {
                    return;
                }
                let req: serde_json::Value = serde_json::from_slice(&req).unwrap_or_default();
                assert_eq!(req["method"], "ide-context", "应请求 ide-context");
                let resp = serde_json::json!({
                    "type": "response",
                    "requestId": req["requestId"],
                    "resultType": "success",
                    "method": "ide-context",
                    "result": { "type": "broadcast", "ideContext": {
                        "activeFile": {
                            "label": "lib.rs", "path": "src/lib.rs",
                            "selection": { "start": {"line":0,"character":0}, "end": {"line":1,"character":2} },
                            "activeSelectionContent": "fn main() {}"
                        },
                        "openTabs": []
                    }}
                });
                let payload = serde_json::to_vec(&resp).unwrap();
                let _ = stream
                    .write_all(&(payload.len() as u32).to_le_bytes())
                    .await;
                let _ = stream.write_all(&payload).await;
            }
        });

        let ctx = fetch_ide_context("/repo").await.expect("应拉到 IDE 上下文");
        let active = ctx.active_file.expect("应有 activeFile");
        assert_eq!(active.descriptor.label, "lib.rs");
        assert_eq!(active.active_selection_content, "fn main() {}");

        let _ = server.await;
        let _ = std::fs::remove_file(sock);
        std::env::remove_var("WEM_IDE_IPC_PATH");
    }
}
