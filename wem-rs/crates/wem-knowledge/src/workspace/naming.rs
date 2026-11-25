//! 文档在工作空间里放在哪个文件夹、叫什么名字。
//!
//! 文件名用标题，标题里不能当文件名的字符替换掉，同一文件夹里重名时加序号。
//! 文件夹用相对工作空间根的路径表达，只接受工作空间里面的相对路径。
//! 这里只有规则，不建目录、不写文件。唯一碰磁盘的地方是给重名的文件认一下，
//! 它是不是同一篇文档。
//!
//! 文件最终落在操作系统上，所以除了本机，还要按最挑的那一个的规矩来：Windows 把
//! 一组名字留给了设备，一条路径最多 260 个字符。在 Linux 上建出来的文件同步到
//! Windows 一样出事，所以这些规矩所有平台都守。

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use super::WorkspaceError;
use crate::wemd::{EXTENSION, Package};

/// 文件名里标题那一段最多这么多个字符。Windows 默认一条路径最多 260 个字符，
/// 给文件夹、序号和扩展名留出余地。
const MAX_STEM_CHARS: usize = 120;

/// 标题里能当文件名用的那部分。文件名不许用的字符换成下划线，首尾的点和空格去掉，
/// 太长的截短，Windows 的设备名后面加下划线，空标题叫「未命名」。
pub(crate) fn file_stem(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|character| {
            let forbidden = matches!(
                character,
                '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'
            );
            if forbidden || character.is_control() {
                '_'
            } else {
                character
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches(|character| character == '.' || character == ' ');
    let short: String = trimmed.chars().take(MAX_STEM_CHARS).collect();
    // 截断可能把一个点或者空格留在末尾，Windows 不认这样的文件名
    let trimmed = short.trim_matches(|character| character == '.' || character == ' ');
    // 整个标题都是不能用的字符时，替换完只剩一串下划线，和没有标题是一回事
    if trimmed.is_empty() || trimmed.chars().all(|character| character == '_') {
        "未命名".to_string()
    } else {
        escape_device_name(trimmed)
    }
}

/// Windows 把这些名字留给了设备，当文件名用会写不进去。带不带扩展名、什么大小写都算：
/// NUL.txt 和 nUL 是同一个设备。撞上了在设备名后面加一个下划线，不能加在整个名字的
/// 末尾，NUL.txt_ 在 Windows 眼里还是 NUL。
fn escape_device_name(stem: &str) -> String {
    match stem.split_once('.') {
        Some((head, rest)) if is_device_name(head) => format!("{head}_.{rest}"),
        _ if is_device_name(stem) => format!("{stem}_"),
        _ => stem.to_string(),
    }
}

fn is_device_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    let serial = |prefix: &str| {
        upper.strip_prefix(prefix).is_some_and(|rest| {
            rest.parse::<u8>()
                .is_ok_and(|digit| (1..=9).contains(&digit))
        })
    };
    matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") || serial("COM") || serial("LPT")
}

/// 给一篇文档定文件名。
///
/// 同名的文件如果是同一篇文档（ID 相同），就沿用这个名字，存盘时覆盖它，所以重复导入
/// 不会多出副本。同名但是别的文档，或者根本不是文档包，就不碰它，加序号往后排。
/// taken 是这个文件夹里这一轮已经发出去的名字。
pub(crate) fn file_name(
    root: &Path,
    folder: &Path,
    title: &str,
    doc_id: &str,
    taken: &mut BTreeSet<String>,
) -> String {
    let stem = file_stem(title);
    let mut name = format!("{stem}.{EXTENSION}");
    let mut serial = 2;
    loop {
        if !taken.contains(&name) {
            let absolute = root.join(folder).join(&name);
            let same_document =
                Package::open(&absolute).is_ok_and(|package| package.doc.id == doc_id);
            if !absolute.exists() || same_document {
                break;
            }
        }
        name = format!("{stem} ({serial}).{EXTENSION}");
        serial += 1;
    }
    taken.insert(name.clone());
    name
}

/// 调用方给的文件夹，换成相对工作空间根的路径。
///
/// 只接受工作空间里的相对路径：不能往上走，不能是绝对路径，也不能落在三个保留目录里。
/// 以点开头的目录扫描时不扫，放进去的文档没有人看得见，所以也不收。
/// 每一段都不能是 Windows 的设备名，那种文件夹在 Windows 上建不出来。
pub(crate) fn folder_path(folder: &str) -> Result<PathBuf, WorkspaceError> {
    let bad = |reason| WorkspaceError::BadFolder {
        folder: folder.to_string(),
        reason,
    };
    let mut path = PathBuf::new();
    for component in Path::new(folder).components() {
        match component {
            Component::Normal(name) => {
                let Some(name) = name.to_str() else {
                    return Err(bad("不是合法的文字"));
                };
                if name.starts_with('.') {
                    return Err(bad("以点开头的目录不扫"));
                }
                if name.split('.').next().is_some_and(is_device_name) {
                    return Err(bad("是 Windows 的设备名，当不了文件夹"));
                }
                path.push(name);
            }
            Component::CurDir => {}
            Component::ParentDir => return Err(bad("不能往上走")),
            Component::RootDir | Component::Prefix(_) => {
                return Err(bad("必须是工作空间里的相对路径"));
            }
        }
    }
    Ok(path)
}

/// 一篇文档所在的文件夹，相对工作空间根。根上的文档得到空路径。
pub(crate) fn folder_of(path: &str) -> PathBuf {
    Path::new(path)
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new(""))
        .to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::wemd::{DocTree, Package};

    #[test]
    fn file_names_come_from_titles() {
        assert_eq!(file_stem("整理登录模块"), "整理登录模块");
        assert_eq!(file_stem("a/b:c"), "a_b_c");
        assert_eq!(file_stem("  名字.  "), "名字");
        assert_eq!(file_stem(""), "未命名");
        assert_eq!(file_stem("///"), "未命名");
    }

    /// 所有平台都躲开设备名：在 Linux 上建出来的 CON.wemd 同步到 Windows 一样出事
    #[test]
    fn windows_device_names_get_an_underscore_on_every_platform() {
        for raw in [
            "CON", "con", "NUL", "nul", "PRN", "Aux", "COM1", "com9", "LPT1", "lpt9",
        ] {
            assert_eq!(file_stem(raw), format!("{raw}_"), "{raw} 是设备名");
        }
        assert_eq!(
            file_stem("NUL.txt"),
            "NUL_.txt",
            "带扩展名也算，下划线加在设备名后面"
        );
        assert_eq!(file_stem("console"), "console");
        assert_eq!(file_stem("COM10"), "COM10", "只有 1 到 9");
        assert_eq!(file_stem("COM"), "COM");
    }

    #[test]
    fn long_titles_are_cut_short_enough_for_a_windows_path() {
        assert_eq!(file_stem(&"长".repeat(200)).chars().count(), MAX_STEM_CHARS);
        assert_eq!(file_stem(&"a".repeat(150)).chars().count(), MAX_STEM_CHARS);
        // 截断把点留在了末尾，去掉
        assert_eq!(
            file_stem(&format!("{}{}", "a".repeat(119), ". . .x")),
            "a".repeat(119)
        );
        assert_eq!(file_stem("短标题"), "短标题");
    }

    #[test]
    fn folders_refuse_windows_device_names() {
        for folder in ["CON", "资料/nul", "资料/COM1.txt/x", "aux"] {
            assert!(
                matches!(folder_path(folder), Err(WorkspaceError::BadFolder { .. })),
                "{folder} 应被拒绝"
            );
        }
        assert!(folder_path("资料/console/COM10").is_ok());
    }

    /// 同名的文件是这一篇自己（改名只改大小写时会碰到）：还是这个名字。
    /// 是别的文档，或者根本不是文档包：往后排，绝不覆盖别人的文件
    #[test]
    fn a_taken_name_is_kept_for_the_same_document_and_skipped_for_anything_else() {
        let root = tempfile::tempdir().unwrap();
        let mut taken = BTreeSet::new();
        // 文件夹是空的：直接用标题
        assert_eq!(
            file_name(root.path(), Path::new(""), "甲", "d-a", &mut taken),
            "甲.wemd"
        );
        Package::new(DocTree::new("d-a", "随便什么标题"))
            .save(&root.path().join("甲.wemd"))
            .unwrap();
        let mut next_round = BTreeSet::new();
        assert_eq!(
            file_name(root.path(), Path::new(""), "甲", "d-a", &mut next_round),
            "甲.wemd"
        );
        // 同名的是另一篇文档，或者不是文档包：往后排
        assert_eq!(
            file_name(root.path(), Path::new(""), "甲", "d-b", &mut next_round),
            "甲 (2).wemd"
        );
        std::fs::write(root.path().join("甲 (2).wemd"), "不是文档包").unwrap();
        assert_eq!(
            file_name(root.path(), Path::new(""), "甲", "d-c", &mut taken),
            "甲 (3).wemd"
        );
    }
}
