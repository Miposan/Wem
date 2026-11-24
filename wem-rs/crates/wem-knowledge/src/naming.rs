//! 文档在空间里放在哪个文件夹、叫什么名字。
//!
//! 文件名用标题，标题里不能当文件名的字符替换掉，同一文件夹里重名时加序号。
//! 文件夹用相对空间根的路径表达，只接受空间里面的相对路径。
//! 这里只有规则，不建目录、不写文件。唯一碰磁盘的地方是给重名的文件认一下，
//! 它是不是同一篇文档。

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use crate::space::RESERVED;
use crate::space::SpaceError;
use crate::wemd::{EXTENSION, Package};

/// 标题里能当文件名用的那部分。文件名不许用的字符换成下划线，首尾的点和空格去掉，
/// 空标题叫「未命名」。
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
    // 整个标题都是不能用的字符时，替换完只剩一串下划线，和没有标题是一回事
    if trimmed.is_empty() || trimmed.chars().all(|character| character == '_') {
        "未命名".to_string()
    } else {
        trimmed.to_string()
    }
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

/// 调用方给的文件夹，换成相对空间根的路径。
///
/// 只接受空间里的相对路径：不能往上走，不能是绝对路径，也不能落在三个保留目录里。
/// 以点开头的目录扫描时不扫，放进去的文档没有人看得见，所以也不收。
pub(crate) fn folder_path(folder: &str) -> Result<PathBuf, SpaceError> {
    let bad = |reason| SpaceError::BadFolder {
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
                if path.as_os_str().is_empty() && RESERVED.contains(&name) {
                    return Err(bad("是空间的保留目录"));
                }
                if name.starts_with('.') {
                    return Err(bad("以点开头的目录不扫"));
                }
                path.push(name);
            }
            Component::CurDir => {}
            Component::ParentDir => return Err(bad("不能往上走")),
            Component::RootDir | Component::Prefix(_) => {
                return Err(bad("必须是空间里的相对路径"));
            }
        }
    }
    Ok(path)
}

/// 一篇文档所在的文件夹，相对空间根。根上的文档得到空路径。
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

    #[test]
    fn file_names_come_from_titles() {
        assert_eq!(file_stem("整理登录模块"), "整理登录模块");
        assert_eq!(file_stem("a/b:c"), "a_b_c");
        assert_eq!(file_stem("  名字.  "), "名字");
        assert_eq!(file_stem(""), "未命名");
        assert_eq!(file_stem("///"), "未命名");
    }
}
