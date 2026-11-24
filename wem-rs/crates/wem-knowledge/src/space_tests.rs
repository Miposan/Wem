use std::collections::BTreeSet;
use std::path::Path;

use crate::index::IndexStore;
use crate::naming::file_name;
use crate::ops::{insert, update};
use crate::space::{Scan, Space, SpaceError};
use crate::wemd::{BlockNode, DocTree, Package, parse};
use wem_protocol::knowledge::{BlockChange, Position};

/// 一篇只有一个段落的文档。body 的长度会变，文件大小跟着变。
fn package(id: &str, title: &str, body: &str) -> Package {
    let text = format!(
        "{{\"id\":\"{id}\",\"type\":\"doc\",\"title\":\"{title}\",\"children\":[\n  {{\"id\":\"{id}-p\",\"type\":\"paragraph\",\"content\":\"{body}\"}}\n]}}\n"
    );
    Package::new(parse(&text).unwrap())
}

fn space(root: &Path) -> Space {
    Space::new(root, IndexStore::open(wem_db::open_memory_db()).unwrap())
}

fn save(root: &Path, relative: &str, package: &Package) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    package.save(&path).unwrap();
}

fn paths(space: &Space) -> Vec<String> {
    let mut found: Vec<String> = space
        .index
        .docs()
        .unwrap()
        .into_iter()
        .map(|doc| doc.path)
        .collect();
    found.sort();
    found
}

#[test]
fn new_files_are_indexed_and_gone_files_are_dropped() {
    let root = tempfile::tempdir().unwrap();
    save(root.path(), "甲.wemd", &package("d-a", "甲", "第一篇"));
    save(root.path(), "笔记/乙.wemd", &package("d-b", "乙", "第二篇"));

    let space = space(root.path());
    let mut indexed = space.scan().unwrap().indexed;
    indexed.sort();
    assert_eq!(indexed, vec!["d-a", "d-b"]);
    assert_eq!(paths(&space), vec!["甲.wemd", "笔记/乙.wemd"]);
    let titles: Vec<String> = space
        .index
        .docs()
        .unwrap()
        .into_iter()
        .map(|doc| doc.title)
        .collect();
    assert_eq!(titles.len(), 2);

    std::fs::remove_file(root.path().join("甲.wemd")).unwrap();
    let again = space.scan().unwrap();
    assert_eq!(again.removed, vec!["d-a"]);
    assert_eq!(again.unchanged, 1);
    assert_eq!(paths(&space), vec!["笔记/乙.wemd"]);
    assert_eq!(space.index.doc_of_block("d-a-p").unwrap(), None);
}

#[test]
fn unchanged_files_are_not_opened() {
    let root = tempfile::tempdir().unwrap();
    save(root.path(), "甲.wemd", &package("d-a", "甲", "第一篇"));
    save(root.path(), "乙.wemd", &package("d-b", "乙", "第二篇"));
    let space = space(root.path());
    space.scan().unwrap();
    let again = space.scan().unwrap();
    assert_eq!(
        again,
        Scan {
            unchanged: 2,
            ..Scan::default()
        }
    );
}

#[test]
fn a_changed_file_is_reindexed() {
    let root = tempfile::tempdir().unwrap();
    save(root.path(), "甲.wemd", &package("d-a", "甲", "短"));
    let space = space(root.path());
    space.scan().unwrap();
    assert!(
        space
            .index
            .search("长了很多的那一段", None, 50)
            .unwrap()
            .is_empty()
    );

    save(
        root.path(),
        "甲.wemd",
        &package("d-a", "甲", "长了很多的那一段"),
    );
    let again = space.scan().unwrap();
    assert_eq!(again.indexed, vec!["d-a"]);
    let hits = space.index.search("长了很多的那一段", None, 50).unwrap();
    assert_eq!(hits.len(), 1);
}

#[test]
fn a_renamed_file_is_relocated_not_reindexed() {
    let root = tempfile::tempdir().unwrap();
    save(root.path(), "甲.wemd", &package("d-a", "甲", "第一篇"));
    let space = space(root.path());
    space.scan().unwrap();

    std::fs::create_dir_all(root.path().join("归档")).unwrap();
    std::fs::rename(
        root.path().join("甲.wemd"),
        root.path().join("归档/丙.wemd"),
    )
    .unwrap();
    let again = space.scan().unwrap();
    assert_eq!(again.relocated, vec!["d-a"]);
    assert!(again.indexed.is_empty(), "改名不该重建索引");
    assert_eq!(space.index.doc_by_path("甲.wemd").unwrap(), None);
    assert_eq!(
        space
            .index
            .doc_by_path("归档/丙.wemd")
            .unwrap()
            .unwrap()
            .title,
        "甲"
    );
}

#[test]
fn reserved_folders_and_dot_files_are_skipped() {
    let root = tempfile::tempdir().unwrap();
    save(root.path(), "甲.wemd", &package("d-a", "甲", "第一篇"));
    save(
        root.path(),
        "assets/乙.wemd",
        &package("d-b", "乙", "不该被扫到"),
    );
    save(
        root.path(),
        ".甲.wemd.tmp",
        &package("d-c", "丙", "临时文件"),
    );
    save(
        root.path(),
        "笔记/.丁.wemd",
        &package("d-d", "丁", "隐藏文件"),
    );
    save(
        root.path(),
        "笔记/assets/戊.wemd",
        &package("d-e", "戊", "更深处的同名目录是用户自己的"),
    );
    std::fs::write(root.path().join("说明.txt"), "不是文档包").unwrap();

    let space = space(root.path());
    space.scan().unwrap();
    assert_eq!(paths(&space), vec!["甲.wemd", "笔记/assets/戊.wemd"]);
}

#[test]
fn a_broken_file_names_itself() {
    let root = tempfile::tempdir().unwrap();
    save(root.path(), "甲.wemd", &package("d-a", "甲", "第一篇"));
    std::fs::write(root.path().join("坏.wemd"), "这不是一个包").unwrap();
    let space = space(root.path());
    let error = space.scan().unwrap_err().to_string();
    assert!(error.contains("坏.wemd"), "应说明是哪个文件打不开: {error}");
}

fn paragraph(id: &str, content: &str) -> BlockNode {
    BlockNode {
        id: id.to_string(),
        block_type: "paragraph".to_string(),
        content: Some(content.to_string()),
        reference: None,
        props: serde_json::Map::new(),
        children: Vec::new(),
    }
}

/// 磁盘上这一篇现在的正文哈希，也就是一个读者读到的那一版
fn hash_on_disk(root: &Path, relative: &str) -> String {
    crate::index::rows::of(&Package::open(&root.join(relative)).unwrap())
        .unwrap()
        .content_hash
}

#[test]
fn editing_goes_through_the_file_and_the_index() {
    let root = tempfile::tempdir().unwrap();
    save(root.path(), "甲.wemd", &package("d-a", "甲", "原来的一段"));
    let space = space(root.path());
    space.scan().unwrap();

    let edited = space
        .edit("d-a", None, |tree| {
            update(
                tree,
                "d-a-p",
                BlockChange {
                    content: Some(Some("改过的一段".into())),
                    ..BlockChange::default()
                },
            )
        })
        .unwrap();
    assert_eq!(
        edited.document.get("d-a-p").unwrap().content.as_deref(),
        Some("改过的一段")
    );

    // 再打开一次，拿到的就是刚改完的这一版
    assert_eq!(space.open("d-a").unwrap(), edited);
    // 索引跟着变了
    assert!(
        space
            .index
            .search("原来的一段", None, 50)
            .unwrap()
            .is_empty()
    );
    assert_eq!(space.index.search("改过的一段", None, 50).unwrap().len(), 1);
    // 再扫一遍，什么都不用做
    assert_eq!(space.scan().unwrap().unchanged, 1);
}

#[test]
fn a_refused_change_leaves_the_file_and_the_index_alone() {
    let root = tempfile::tempdir().unwrap();
    save(root.path(), "甲.wemd", &package("d-a", "甲", "原来的一段"));
    let space = space(root.path());
    space.scan().unwrap();

    let error = space
        .edit("d-a", None, |tree| {
            update(tree, "没有这个块", BlockChange::default())
        })
        .unwrap_err();
    assert!(matches!(error, SpaceError::Op { .. }), "{error}");
    assert!(matches!(
        space.edit("没有这篇", None, |_| Ok(())).unwrap_err(),
        SpaceError::UnknownDoc(_)
    ));

    assert_eq!(
        Package::open(&root.path().join("甲.wemd")).unwrap(),
        package("d-a", "甲", "原来的一段")
    );
    assert_eq!(space.index.search("原来的一段", None, 50).unwrap().len(), 1);
    assert_eq!(space.scan().unwrap().unchanged, 1);
}

#[test]
fn a_change_must_be_based_on_what_the_writer_read() {
    let root = tempfile::tempdir().unwrap();
    save(root.path(), "甲.wemd", &package("d-a", "甲", "第一版"));
    let space = space(root.path());
    space.scan().unwrap();
    let read = hash_on_disk(root.path(), "甲.wemd");

    // 带着读到的版本，改得动
    space
        .edit("d-a", Some(&read), |tree| {
            insert(tree, Position::default(), paragraph("n1", "新的一段"))
        })
        .unwrap();
    assert_ne!(hash_on_disk(root.path(), "甲.wemd"), read);

    // 还拿旧版本来的，拒绝，文件不动
    let error = space
        .edit("d-a", Some(&read), |tree| {
            insert(tree, Position::default(), paragraph("n2", "又一段"))
        })
        .unwrap_err();
    assert!(matches!(error, SpaceError::Stale { .. }), "{error}");
    let on_disk = Package::open(&root.path().join("甲.wemd")).unwrap();
    assert!(on_disk.doc.get("n1").is_some());
    assert!(on_disk.doc.get("n2").is_none());
}

#[test]
fn a_new_document_is_written_indexed_and_openable() {
    let root = tempfile::tempdir().unwrap();
    let space = space(root.path());

    let opened = space.create("", "第一篇").unwrap();
    assert_eq!(opened.document.title, "第一篇");
    assert_eq!(opened.document.block_type, DocTree::KIND);
    assert!(opened.document.children.is_empty());
    assert!(!opened.version.is_empty());
    assert!(
        root.path().join("第一篇.wemd").exists(),
        "文件名用标题，文件在空间根上"
    );
    assert_eq!(space.index.docs().unwrap().len(), 1);
    assert_eq!(
        space.open(&opened.document.id).unwrap(),
        opened,
        "打开拿到的和刚建的一样，版本号也一样"
    );
}

#[test]
fn a_new_document_can_start_in_a_folder() {
    let root = tempfile::tempdir().unwrap();
    let space = space(root.path());

    let opened = space.create("资料/读书", "笔记").unwrap();
    assert!(
        root.path()
            .join("资料")
            .join("读书")
            .join("笔记.wemd")
            .exists()
    );
    assert_eq!(space.index.docs().unwrap()[0].path, "资料/读书/笔记.wemd");
    assert_eq!(space.open(&opened.document.id).unwrap(), opened);
}

#[test]
fn folders_are_checked_before_anything_is_written() {
    let root = tempfile::tempdir().unwrap();
    let space = space(root.path());
    let outside = [
        "..",
        "../外面",
        "/根下",
        "assets",
        "widgets/plugins",
        ".隐藏",
        "./.git/x",
    ];
    for folder in outside {
        assert!(
            matches!(
                space.create(folder, "甲"),
                Err(SpaceError::BadFolder { .. })
            ),
            "{folder} 应被拒绝"
        );
    }
    if cfg!(windows) {
        assert!(
            matches!(
                space.create("C:\\外面", "甲"),
                Err(SpaceError::BadFolder { .. })
            ),
            "盘符开头的路径应被拒绝"
        );
    }
    assert!(space.index.docs().unwrap().is_empty(), "什么都没写");
    assert_eq!(
        std::fs::read_dir(root.path()).unwrap().count(),
        0,
        "连文件夹都没建"
    );
}

#[test]
fn renaming_a_document_renames_its_file_and_keeps_its_id() {
    let root = tempfile::tempdir().unwrap();
    save(root.path(), "甲.wemd", &package("d-a", "甲", "正文"));
    let space = space(root.path());
    space.scan().unwrap();

    let opened = space.rename("d-a", None, "乙").unwrap();
    assert_eq!(opened.document.title, "乙");
    assert_eq!(opened.document.id, "d-a", "ID 不变，引用它的链接不会断");
    assert!(root.path().join("乙.wemd").exists());
    assert!(!root.path().join("甲.wemd").exists(), "旧文件不在了");
    assert_eq!(space.index.docs().unwrap()[0].path, "乙.wemd");
    assert_eq!(space.open("d-a").unwrap(), opened);
    assert_eq!(
        space.scan().unwrap().unchanged,
        1,
        "扫描认得这就是原来那一篇"
    );

    let same = space.rename("d-a", Some(&opened.version), "乙").unwrap();
    assert_eq!(same, opened, "标题没变，什么都没动");
}

#[test]
fn a_new_document_with_a_taken_title_gets_a_number() {
    let root = tempfile::tempdir().unwrap();
    let space = space(root.path());
    space.create("", "甲").unwrap();
    space.create("", "甲").unwrap();

    let paths: Vec<String> = space
        .index
        .docs()
        .unwrap()
        .into_iter()
        .map(|doc| doc.path)
        .collect();
    assert_eq!(
        paths,
        vec!["甲 (2).wemd".to_string(), "甲.wemd".to_string()]
    );
}

#[test]
fn moving_a_document_moves_its_file() {
    let root = tempfile::tempdir().unwrap();
    save(root.path(), "甲.wemd", &package("d-a", "甲", "正文"));
    let space = space(root.path());
    space.scan().unwrap();
    let before = space.open("d-a").unwrap();

    let moved = space.move_to("d-a", Some(&before.version), "资料").unwrap();
    assert!(root.path().join("资料").join("甲.wemd").exists());
    assert!(!root.path().join("甲.wemd").exists());
    assert_eq!(space.index.docs().unwrap()[0].path, "资料/甲.wemd");
    assert_eq!(space.open("d-a").unwrap(), moved);

    assert_eq!(
        space.move_to("d-a", None, "资料").unwrap(),
        moved,
        "已经在这个文件夹里，什么都没动"
    );
    assert!(matches!(
        space.move_to("d-a", None, "..").unwrap_err(),
        SpaceError::BadFolder { .. }
    ));
}

#[test]
fn deleting_a_document_removes_its_file_and_its_rows() {
    let root = tempfile::tempdir().unwrap();
    save(root.path(), "甲.wemd", &package("d-a", "甲", "正文"));
    let space = space(root.path());
    space.scan().unwrap();
    let opened = space.open("d-a").unwrap();

    space.delete("d-a", Some(&opened.version)).unwrap();
    assert!(!root.path().join("甲.wemd").exists());
    assert!(space.index.docs().unwrap().is_empty());
    assert!(matches!(
        space.open("d-a").unwrap_err(),
        SpaceError::UnknownDoc(_)
    ));
}

#[test]
fn dropping_the_index_and_rescanning_gives_the_same_rows() {
    let root = tempfile::tempdir().unwrap();
    save(
        root.path(),
        "甲.wemd",
        &package("d-a", "甲", "工具系统的笔记"),
    );
    save(
        root.path(),
        "资料/乙.wemd",
        &package("d-b", "乙", "别的内容"),
    );
    let space = space(root.path());
    space.scan().unwrap();
    let before = space.index.docs().unwrap();
    let hits_before = space.index.search("工具", None, 50).unwrap();

    space.index.clear().unwrap();
    assert!(space.index.docs().unwrap().is_empty(), "索引已经清空");

    space.scan().unwrap();
    assert_eq!(
        space.index.docs().unwrap(),
        before,
        "删掉索引重建之后，行和重建前一致"
    );
    assert_eq!(space.index.search("工具", None, 50).unwrap(), hits_before);
}

#[test]
fn a_copied_file_is_reported_not_adopted() {
    let root = tempfile::tempdir().unwrap();
    save(root.path(), "甲.wemd", &package("d-a", "甲", "正文"));
    let space = space(root.path());
    space.scan().unwrap();
    // 手工复制了一份：两个文件里是同一篇文档
    std::fs::copy(
        root.path().join("甲.wemd"),
        root.path().join("甲 - 副本.wemd"),
    )
    .unwrap();

    for _ in 0..2 {
        let scan = space.scan().unwrap();
        assert_eq!(scan.duplicates, vec!["甲 - 副本.wemd".to_string()]);
        assert!(scan.relocated.is_empty(), "不能把它当成改名");
        let left = space.index.docs().unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].path, "甲.wemd", "认的还是登记在案的那一个");
    }
}

#[test]
fn a_file_name_never_overwrites_someone_elses_file() {
    let root = tempfile::tempdir().unwrap();
    let mut taken = BTreeSet::new();
    // 文件夹是空的：直接用标题
    assert_eq!(
        file_name(root.path(), Path::new(""), "甲", "d-a", &mut taken),
        "甲.wemd"
    );
    // 这一篇已经导出过一次。再导一轮，名单是新的，还是拿到同一个名字
    save(
        root.path(),
        "甲.wemd",
        &package("d-a", "随便什么标题", "正文"),
    );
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
