//! 结构规矩里唯一需要工具盯的一条：agent 里每层只认识它下面的层。
//!
//! 同一个 crate 里，上层的名字对下层天然可见，编译器管不了，回头引用会一条条长出来。
//! 这里读源码正文（去掉注释行和测试模块），把向上的引用、同层平级之间的引用、
//! 共用层认识别的东西，逐处列出来。
//!
//! 现状里还没改齐的写进豁免清单。清单只许缩短：新出现的违反直接失败，
//! 清单里有一条已经不成立也失败，提醒把它删掉。
//!
//! 放在入口包里，因为查的是整个内核。放在源码里而不是 tests 目录下，因为集成测试
//! 每次都要重新链接 wem.exe，而正在运行的终端界面占着这个文件。
#![cfg(test)]

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// 层内次序，数字小的在下面。同数字的两个互不相识。
const LAYERS: &[(&str, u8)] = &[
    ("provider", 1),
    ("shell", 1),
    ("permission", 2),
    ("hooks", 2),
    ("tasks", 3),
    ("tools", 4),
    ("context", 5),
    ("runtime", 6),
    ("sessions", 7),
];

/// 共用层的文件：内核里几层都要用、谁也不属于的东西，谁也不认识。
const SHARED: &[&str] = &[
    "event_stream.rs",
    "ledger.rs",
    "source_id.rs",
    "estimate.rs",
];

/// 还没改齐的违反，写成「文件 -> 被引用的模块」。
const DEBT: &[&str] = &[
    "agent/context/compact.rs -> runtime",
    "agent/context/compact.rs -> sessions",
    "agent/context/manager.rs -> runtime",
    "agent/context/pipeline.rs -> sessions",
    "agent/runtime/agent.rs -> sessions",
    "agent/runtime/loop_runner.rs -> sessions",
    "agent/runtime/tool_executor.rs -> sessions",
    "agent/shell/executor.rs -> tasks",
    "agent/shell/executor.rs -> tools",
    "agent/shell/invocation.rs -> tools",
    "agent/tasks/registry.rs -> tools",
    "agent/tools/context.rs -> runtime",
    "agent/tools/tool_surface.rs -> context",
];

fn workspace_root() -> PathBuf {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    // wem 在 crates/wem，往上两级是 wem-rs
    manifest
        .parent()
        .and_then(Path::parent)
        .expect("CARGO_MANIFEST_DIR 在 crates/wem 下面，往上两级一定是 wem-rs")
        .to_path_buf()
}

fn sources_under(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = fs::read_dir(dir).expect("目录应该读得到");
    for entry in entries {
        let path = entry.expect("目录项应该读得到").path();
        if path.is_dir() {
            sources_under(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// 正文里的一行，带它在文件里的行号。注释行和测试模块不算正文。
fn body(path: &Path) -> Vec<(usize, String)> {
    let text = fs::read_to_string(path).expect("源码应该读得到");
    let cut = text.find("#[cfg(test)]").unwrap_or(text.len());
    text[..cut]
        .lines()
        .enumerate()
        .map(|(index, line)| (index + 1, line.to_string()))
        .filter(|(_, line)| !line.trim_start().starts_with("//"))
        .collect()
}

/// 相对于 wem-rs/crates 的路径，分隔符固定用斜杠，豁免清单里好写。
fn relative(path: &Path) -> String {
    path.strip_prefix(workspace_root())
        .expect("源码一定在 wem-rs 里")
        .strip_prefix("crates")
        .expect("源码一定在 wem-rs/crates 里")
        .to_string_lossy()
        .replace('\\', "/")
}

fn rank(module: &str) -> Option<u8> {
    LAYERS
        .iter()
        .find(|(name, _)| *name == module)
        .map(|(_, rank)| *rank)
}

/// 这一行有没有引用到 agent 下的某个模块。认三种写法：带路径的、整模块导入的、
/// 花括号里分组导入的。
fn references(line: &str, target: &str) -> bool {
    let Some((_, tail)) = line.split_once("crate::agent::") else {
        return false;
    };
    if let Some(inner) = tail.strip_prefix('{') {
        let Some((group, _)) = inner.split_once('}') else {
            return false;
        };
        return group
            .split([',', ' '])
            .filter(|item| !item.is_empty())
            .any(|item| {
                item == target
                    || item
                        .strip_prefix(target)
                        .is_some_and(|rest| rest.starts_with("::"))
            });
    }
    target == tail
        || tail
            .strip_prefix(target)
            .is_some_and(|rest| rest.starts_with("::"))
}

fn module_of(path: &Path) -> Option<String> {
    let rel = relative(path);
    let rest = rel.strip_prefix("wem-agent/src/agent/")?;
    let first = rest.split(['/', '\\']).next()?;
    let name = first.strip_suffix(".rs").unwrap_or(first);
    let file_name = path.file_name()?.to_string_lossy();
    // 测试夹具和端到端用例不是结构的一部分
    if file_name == "e2e_tests.rs" || file_name == "test_support.rs" {
        return None;
    }
    rank(name).map(|_| name.to_string())
}

#[test]
fn agent_layers_only_point_downward() {
    let mut files = Vec::new();
    sources_under(
        &workspace_root().join("crates/wem-agent/src/agent"),
        &mut files,
    );

    let mut found: BTreeSet<String> = BTreeSet::new();
    let mut offenders: Vec<String> = Vec::new();
    let mut shared_offenders: Vec<String> = Vec::new();
    for path in &files {
        let rel = relative(path);
        if SHARED
            .iter()
            .any(|name| rel == format!("wem-agent/src/agent/{name}"))
        {
            for (number, line) in body(path) {
                if line.contains("crate::agent::") || line.contains("crate::repo") {
                    shared_offenders.push(format!("{rel}:{number}：{}", line.trim()));
                }
            }
            continue;
        }
        let Some(source) = module_of(path) else {
            continue;
        };
        let source_rank = rank(&source).expect("module_of 只放行在层表里的模块");
        let mut per_target: Vec<(String, usize, usize)> = Vec::new();
        for (number, line) in body(path) {
            for (target, target_rank) in LAYERS {
                if *target == source || !references(&line, target) {
                    continue;
                }
                if *target_rank >= source_rank {
                    match per_target.iter_mut().find(|hit| hit.0 == *target) {
                        Some(hit) => hit.2 += 1,
                        None => per_target.push((target.to_string(), number, 1)),
                    }
                }
            }
        }
        for (target, first, count) in per_target {
            let key = format!(
                "{} -> {target}",
                rel.strip_prefix("wem-agent/src/").unwrap_or(&rel)
            );
            if DEBT.contains(&key.as_str()) {
                found.insert(key);
            } else {
                offenders.push(format!("{rel}:{first}：引用 {target}，共 {count} 处"));
            }
        }
    }

    let stale: Vec<&str> = DEBT
        .iter()
        .filter(|entry| !found.contains(**entry))
        .copied()
        .collect();
    assert!(
        offenders.is_empty() && stale.is_empty() && shared_offenders.is_empty(),
        "下层引用了上层，或者同层的两个互相认识：\n{}\n共用层的文件认识了别的东西：\n{}\n豁免清单里已经不成立的条目，删掉它：{:?}",
        offenders.join("\n"),
        shared_offenders.join("\n"),
        stale
    );
}
