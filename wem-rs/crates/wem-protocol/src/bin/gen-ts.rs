//! 生成 Web/VSCode 共用的 TypeScript 协议绑定。
//!
//! 每个客户端保留自己的生成副本；运行时仍由各客户端独立实现。

use std::path::PathBuf;

use ts_rs::TS;
use wem_protocol::context::ContextSnapshot;
use wem_protocol::rpc::{methods, notifications};
use wem_protocol::session::{
    AgentStreamEvent, PluginManifest, SessionMetadataNotification, SessionSnapshot,
    TaskOutputResult,
};

fn main() {
    let mut args = std::env::args_os().skip(1);
    let Some(first) = args.next() else {
        eprintln!("usage: gen-ts <output-dir> [<output-dir> ...]");
        std::process::exit(2);
    };
    let mut dirs = vec![PathBuf::from(first)];
    dirs.extend(args.map(PathBuf::from));

    for dir in dirs {
        if let Err(error) = SessionSnapshot::export_all_to(&dir) {
            eprintln!("generate {} failed: {error}", dir.display());
            std::process::exit(1);
        }
        if let Err(error) = AgentStreamEvent::export_all_to(&dir) {
            eprintln!(
                "generate AgentStreamEvent to {} failed: {error}",
                dir.display()
            );
            std::process::exit(1);
        }
        if let Err(error) = SessionMetadataNotification::export_all_to(&dir) {
            eprintln!(
                "generate SessionMetadataNotification to {} failed: {error}",
                dir.display()
            );
            std::process::exit(1);
        }
        if let Err(error) = PluginManifest::export_all_to(&dir) {
            eprintln!(
                "generate PluginManifest to {} failed: {error}",
                dir.display()
            );
            std::process::exit(1);
        }
        if let Err(error) = TaskOutputResult::export_all_to(&dir) {
            eprintln!(
                "generate TaskOutputResult to {} failed: {error}",
                dir.display()
            );
            std::process::exit(1);
        }
        if let Err(error) = ContextSnapshot::export_all_to(&dir) {
            eprintln!(
                "generate ContextSnapshot to {} failed: {error}",
                dir.display()
            );
            std::process::exit(1);
        }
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
        if let Err(error) = trim_trailing_whitespace(&dir) {
            eprintln!(
                "normalize generated files in {} failed: {error}",
                dir.display()
            );
            std::process::exit(1);
        }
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

fn ts_ident(value: &str) -> String {
    value
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
        .collect()
}
