//! 生成 Web/VSCode 共用的 TypeScript 协议绑定。
//!
//! 每个客户端保留自己的生成副本；运行时仍由各客户端独立实现。

use std::path::{Path, PathBuf};

use ts_rs::TS;
use wem_protocol::settings::{MASKED_KEY_PREFIX, McpServerConfig};
use wem_protocol::wire::agent::audio::AudioSection;
use wem_protocol::wire::agent::config::AgentSection;
use wem_protocol::wire::agent::context::ContextSnapshot;
use wem_protocol::wire::agent::event::AgentStreamEvent;
use wem_protocol::wire::agent::mcp::McpStatus;
use wem_protocol::wire::agent::model::{ModelList, ProviderModels};
use wem_protocol::wire::agent::session::{
    AgentErrorNotification, CreatedSession, SessionList, SessionMetadataNotification,
    SessionSnapshot,
};
use wem_protocol::wire::agent::snapshot::TaskOutputResult;

use wem_protocol::wire::knowledge::{
    AssetsPutParams, AssetsPutResult, Backlink, BlockChange, BlockLookup, BlockSearch,
    BlocksLookupParams, BlocksLookupResult, BlocksRefsParams, BlocksRefsResult,
    DocumentChangeNotification, DocumentList, DocumentSnapshot, DocumentSummary, Position,
    SearchHit, WorkspaceInfo,
};
use wem_protocol::wire::rpc::{methods, notifications};

fn main() {
    let mut args = std::env::args_os().skip(1);
    let Some(first) = args.next() else {
        eprintln!("usage: gen-ts <output-dir> [<output-dir> ...]");
        std::process::exit(2);
    };
    let mut dirs = vec![PathBuf::from(first)];
    dirs.extend(args.map(PathBuf::from));

    for dir in dirs {
        // 先清空再生成：类型改名或废弃后，上一轮的 .ts 会成为尸体，
        // 而 -Check 只比 git diff，尸体反而让检查通过
        if let Err(error) = clear_generated(&dir) {
            eprintln!("clear {} failed: {error}", dir.display());
            std::process::exit(1);
        }
        export::<SessionSnapshot>(&dir);
        export::<AgentStreamEvent>(&dir);
        export::<wem_protocol::wire::agent::snapshot::EventCursor>(&dir);
        export::<SessionMetadataNotification>(&dir);
        export::<TaskOutputResult>(&dir);
        export::<ContextSnapshot>(&dir);
        export::<SessionList>(&dir);
        export::<CreatedSession>(&dir);
        export::<AgentErrorNotification>(&dir);
        export::<AgentSection>(&dir);
        export::<AudioSection>(&dir);
        export::<McpStatus>(&dir);
        export::<ModelList>(&dir);
        export::<ProviderModels>(&dir);
        export::<DocumentSnapshot>(&dir);
        export::<DocumentList>(&dir);
        export::<DocumentChangeNotification>(&dir);
        export::<DocumentSummary>(&dir);
        export::<SearchHit>(&dir);
        export::<BlockSearch>(&dir);
        export::<Position>(&dir);
        export::<BlockChange>(&dir);
        export::<Backlink>(&dir);
        export::<BlocksRefsParams>(&dir);
        export::<BlocksRefsResult>(&dir);
        export::<BlockLookup>(&dir);
        export::<BlocksLookupParams>(&dir);
        export::<BlocksLookupResult>(&dir);
        export::<AssetsPutParams>(&dir);
        export::<AssetsPutResult>(&dir);
        export::<WorkspaceInfo>(&dir);
        export::<McpServerConfig>(&dir);
        let method_entries = methods::ALL
            .iter()
            .map(|value| format!("  {}: {:?},", ts_ident(value), value))
            .collect::<Vec<_>>()
            .join("\n");
        let notification_entries = notifications::ALL
            .iter()
            .map(|value| format!("  {}: {:?},", ts_ident(value), value))
            .collect::<Vec<_>>()
            .join("\n");
        let source = format!(
            "// This file was generated from wem-protocol. Do not edit manually.\n\
             export const rpcMethods = {{\n{method_entries}\n}} as const;\n\
             export const rpcNotifications = {{\n{notification_entries}\n}} as const;\n"
        );
        if let Err(error) = std::fs::write(dir.join("rpcMethods.ts"), source) {
            eprintln!("generate rpc methods to {} failed: {error}", dir.display());
            std::process::exit(1);
        }
        // 两端约定的字面量：Rust 常量落成 TS 常量。前端从这里取，不手抄一份
        let constants = format!(
            "// This file was generated from wem-protocol. Do not edit manually.\n\
             export const MASKED_KEY_PREFIX = {MASKED_KEY_PREFIX:?};\n"
        );
        if let Err(error) = std::fs::write(dir.join("protocolConstants.ts"), constants) {
            eprintln!(
                "generate protocol constants to {} failed: {error}",
                dir.display()
            );
            std::process::exit(1);
        }
        if let Err(error) = trim_trailing_whitespace(&dir) {
            eprintln!(
                "normalize generated files in {} failed: {error}",
                dir.display()
            );
            std::process::exit(1);
        }
    }
}

/// 导出一个类型，连同它依赖的类型。失败就带着类型名退出。
fn export<T: TS + 'static>(dir: &Path) {
    if let Err(error) = T::export_all_to(dir) {
        eprintln!(
            "generate {} to {} failed: {error}",
            T::name(),
            dir.display()
        );
        std::process::exit(1);
    }
}

fn trim_trailing_whitespace(dir: &std::path::Path) -> std::io::Result<()> {
    fn visit(dir: &std::path::Path) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            if path.is_dir() {
                visit(&path)?;
                continue;
            }
            if path.extension().and_then(|value| value.to_str()) != Some("ts") {
                continue;
            }
            let source = std::fs::read_to_string(&path)?;
            let normalized = source
                .lines()
                .map(str::trim_end)
                .collect::<Vec<_>>()
                .join("\n")
                + "\n";
            if source != normalized {
                std::fs::write(path, normalized)?;
            }
        }
        Ok(())
    }
    visit(dir)
}

/// 删掉生成目录里所有的 .ts（含子目录），并把清空的子目录一并删掉。
/// 这些文件全部由本程序产出，手改本就违反文件头「不要手动编辑」的约定。
fn clear_generated(dir: &Path) -> std::io::Result<()> {
    fn visit(dir: &Path) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            if path.is_dir() {
                visit(&path)?;
                // 子目录空了就删；ts-rs 会按需重建（如 serde_json/JsonValue.ts）
                let _ = std::fs::remove_dir(&path);
                continue;
            }
            if path.extension().and_then(|value| value.to_str()) == Some("ts") {
                std::fs::remove_file(&path)?;
            }
        }
        Ok(())
    }
    if dir.exists() {
        visit(dir)?;
    }
    Ok(())
}

fn ts_ident(value: &str) -> String {
    value
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
        .collect()
}
