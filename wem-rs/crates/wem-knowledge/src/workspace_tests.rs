use std::collections::BTreeSet;
use std::path::Path;

use crate::index::IndexStore;
use crate::naming::file_name;
use crate::ops::{insert, update};
use crate::wemd::{AssetId, BlockNode, DocTree, Package, parse};
use crate::workspace::{Scan, Workspace, WorkspaceError};
use wem_protocol::knowledge::{BlockChange, Position};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR";

/// 一篇只有一个段落的文档。body 的长度会变，文件大小跟着变。
fn package(id: &str, title: &str, body: &str) -> Package {
    let text = format!(
        "{{\"id\":\"{id}\",\"type\":\"doc\",\"title\":\"{title}\",\"children\":[\n  {{\"id\":\"{id}-p\",\"type\":\"paragraph\",\"content\":\"{body}\"}}\n]}}\n"
    );
    Package::new(parse(&text).unwrap())
}

fn workspace(root: &Path) -> Workspace {
    Workspace::new(root, IndexStore::open_memory())
}

fn save(root: &Path, relative: &str, package: &Package) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    package.save(&path).unwrap();
}

fn paths(workspace: &Workspace) -> Vec<String> {
    let mut found: Vec<String> = workspace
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

    let workspace = workspace(root.path());
    let mut indexed = workspace.scan().unwrap().indexed;
    indexed.sort();
    assert_eq!(indexed, vec!["d-a", "d-b"]);
    assert_eq!(paths(&workspace), vec!["甲.wemd", "笔记/乙.wemd"]);
    let titles: Vec<String> = workspace
        .index
        .docs()
        .unwrap()
        .into_iter()
        .map(|doc| doc.title)
        .collect();
    assert_eq!(titles.len(), 2);

    std::fs::remove_file(root.path().join("甲.wemd")).unwrap();
    let again = workspace.scan().unwrap();
    assert_eq!(again.removed, vec!["d-a"]);
    assert_eq!(again.unchanged, 1);
    assert_eq!(paths(&workspace), vec!["笔记/乙.wemd"]);
    assert_eq!(workspace.index.doc_of_block("d-a-p").unwrap(), None);
}

#[test]
fn unchanged_files_are_not_opened() {
    let root = tempfile::tempdir().unwrap();
    save(root.path(), "甲.wemd", &package("d-a", "甲", "第一篇"));
    save(root.path(), "乙.wemd", &package("d-b", "乙", "第二篇"));
    let workspace = workspace(root.path());
    workspace.scan().unwrap();
    let again = workspace.scan().unwrap();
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
    let workspace = workspace(root.path());
    workspace.scan().unwrap();
    assert!(
        workspace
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
    let again = workspace.scan().unwrap();
    assert_eq!(again.indexed, vec!["d-a"]);
    let hits = workspace
        .index
        .search("长了很多的那一段", None, 50)
        .unwrap();
    assert_eq!(hits.len(), 1);
}

#[test]
fn a_renamed_file_is_relocated_not_reindexed() {
    let root = tempfile::tempdir().unwrap();
    save(root.path(), "甲.wemd", &package("d-a", "甲", "第一篇"));
    let workspace = workspace(root.path());
    workspace.scan().unwrap();

    std::fs::create_dir_all(root.path().join("归档")).unwrap();
    std::fs::rename(
        root.path().join("甲.wemd"),
        root.path().join("归档/丙.wemd"),
    )
    .unwrap();
    let again = workspace.scan().unwrap();
    assert_eq!(again.relocated, vec!["d-a"]);
    assert!(again.indexed.is_empty(), "改名不该重建索引");
    assert_eq!(workspace.index.doc_by_path("甲.wemd").unwrap(), None);
    assert_eq!(
        workspace
            .index
            .doc_by_path("归档/丙.wemd")
            .unwrap()
            .unwrap()
            .title,
        "甲"
    );
}

#[test]
fn dot_files_are_skipped() {
    let root = tempfile::tempdir().unwrap();
    save(root.path(), "甲.wemd", &package("d-a", "甲", "第一篇"));
    save(
        root.path(),
        "笔记/乙.wemd",
        &package("d-b", "乙", "别的文件夹照常扫"),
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
    std::fs::write(root.path().join("说明.txt"), "不是文档包").unwrap();

    let workspace = workspace(root.path());
    workspace.scan().unwrap();
    assert_eq!(paths(&workspace), vec!["甲.wemd", "笔记/乙.wemd"]);
}

/// 工作空间套工作空间：里面的文件夹自己成为一个工作空间之后，它的文档只属于里面那个
#[test]
fn a_nested_workspace_keeps_its_own_documents() {
    let outer = tempfile::tempdir().unwrap();
    save(
        outer.path(),
        "外面的.wemd",
        &package("d-a", "外面", "外层的文档"),
    );
    save(
        outer.path(),
        "里面/里面的.wemd",
        &package("d-b", "里面", "里层的文档"),
    );

    // 里面的文件夹还只是一个普通的子文件夹，外层照常扫到它的文档
    let workspace = workspace(outer.path());
    workspace.scan().unwrap();
    assert_eq!(paths(&workspace), vec!["外面的.wemd", "里面/里面的.wemd"]);

    // 把里面打开成工作空间之后，外层不再把它的文档当成自己的
    Workspace::init(&outer.path().join("里面")).unwrap();
    let scan = workspace.scan().unwrap();
    assert_eq!(paths(&workspace), vec!["外面的.wemd"]);
    assert_eq!(scan.removed, vec!["d-b"], "外层索引里它的行让位");
}

/// 初始化一个工作空间：文件夹里只多出一个 .wem，原来有什么都不动
#[test]
fn initializing_a_folder_makes_it_a_workspace() {
    let root = tempfile::tempdir().unwrap();
    save(root.path(), "甲.wemd", &package("d-a", "甲", "第一篇"));
    std::fs::write(root.path().join("说明.txt"), "原来的文件").unwrap();

    let workspace = Workspace::init(root.path()).unwrap();
    let mut top: Vec<String> = std::fs::read_dir(workspace.root())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    top.sort();
    assert_eq!(top, vec![".wem", "甲.wemd", "说明.txt"], "只多出一个 .wem");

    let meta = workspace.root().join(".wem");
    assert_eq!(
        std::fs::read_to_string(meta.join(".gitignore")).unwrap(),
        "*\n",
        "自带一条星号的忽略规则，整个目录不进 git 的状态"
    );
    assert!(meta.join("index.sqlite").is_file(), "索引库在 .wem 里");
    assert!(
        workspace.index().docs().unwrap().is_empty(),
        "打开不扫描，索引要扫一遍才有"
    );

    workspace.scan().unwrap();
    assert_eq!(workspace.index().docs().unwrap().len(), 1);

    // 再打开一次还是这个工作空间，索引还在，不用重扫
    let again = Workspace::init(root.path()).unwrap();
    assert_eq!(again.root(), workspace.root());
    assert_eq!(again.index().docs().unwrap().len(), 1);
}

#[test]
fn deleting_the_meta_dir_turns_a_workspace_back_into_a_folder() {
    let root = tempfile::tempdir().unwrap();
    save(root.path(), "甲.wemd", &package("d-a", "甲", "第一篇"));
    Workspace::init(root.path()).unwrap().scan().unwrap();

    std::fs::remove_dir_all(root.path().join(".wem")).unwrap();
    assert!(root.path().join("甲.wemd").is_file(), "文档一个不少");
    // 没有 .wem 就只是一个文件夹：打开它会被拒，不会顺手替它初始化
    assert!(matches!(
        Workspace::open(root.path()),
        Err(WorkspaceError::NotInitialized { .. })
    ));
    assert!(!root.path().join(".wem").exists(), "打开不写任何东西");
    // 重新初始化：索引从文档重建
    let workspace = Workspace::init(root.path()).unwrap();
    assert!(workspace.index().docs().unwrap().is_empty(), "索引是新的");
    workspace.scan().unwrap();
    assert_eq!(workspace.index().docs().unwrap().len(), 1, "扫一遍就回来");
}

/// 打开一个从没初始化过的文件夹会被拒，而且不往文件夹里写东西
#[test]
fn opening_a_folder_that_was_never_initialized_is_refused() {
    let root = tempfile::tempdir().unwrap();
    save(root.path(), "甲.wemd", &package("d-a", "甲", "第一篇"));
    assert!(matches!(
        Workspace::open(root.path()),
        Err(WorkspaceError::NotInitialized { .. })
    ));
    assert!(!root.path().join(".wem").exists(), "打开不写任何东西");
}

#[test]
fn only_an_existing_folder_can_be_opened() {
    let root = tempfile::tempdir().unwrap();
    assert!(
        matches!(
            Workspace::open(&root.path().join("没有这个文件夹")),
            Err(WorkspaceError::OpenRoot { .. })
        ),
        "文件夹不在就打不开"
    );
    let file = root.path().join("a.txt");
    std::fs::write(&file, "").unwrap();
    assert!(
        matches!(
            Workspace::open(&file),
            Err(WorkspaceError::NotAFolder { .. })
        ),
        "文件不是工作空间"
    );
}

#[test]
fn a_broken_file_is_reported_and_the_others_are_still_indexed() {
    let root = tempfile::tempdir().unwrap();
    save(root.path(), "甲.wemd", &package("d-a", "甲", "第一篇"));
    std::fs::write(root.path().join("坏.wemd"), "这不是一个包").unwrap();
    save(root.path(), "笔记/乙.wemd", &package("d-b", "乙", "第二篇"));

    let workspace = workspace(root.path());
    let scan = workspace.scan().unwrap();
    let mut indexed = scan.indexed;
    indexed.sort();
    assert_eq!(indexed, vec!["d-a", "d-b"], "坏包不挡别的文档进索引");
    assert_eq!(paths(&workspace), vec!["甲.wemd", "笔记/乙.wemd"]);
    assert_eq!(scan.broken.len(), 1, "报的是打不开的那个包");
    assert_eq!(scan.broken[0].path, "坏.wemd");
    assert!(
        scan.broken[0].error.contains("坏.wemd"),
        "应说明是哪个文件打不开: {}",
        scan.broken[0].error
    );
}

/// 登记在案的文件读不出来：可能是别的工具正在写，索引里它原来的行留着不动
#[test]
fn a_registered_document_that_cannot_be_read_keeps_its_rows() {
    let root = tempfile::tempdir().unwrap();
    save(root.path(), "甲.wemd", &package("d-a", "甲", "第一篇"));
    let workspace = workspace(root.path());
    workspace.scan().unwrap();

    std::fs::write(root.path().join("甲.wemd"), "写了一半").unwrap();
    let scan = workspace.scan().unwrap();
    assert_eq!(scan.broken.len(), 1);
    assert!(scan.removed.is_empty(), "不能因为读不出来就把它删了");
    assert_eq!(paths(&workspace), vec!["甲.wemd"]);
    assert_eq!(
        workspace.index.doc_of_block("d-a-p").unwrap().as_deref(),
        Some("d-a")
    );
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
    let workspace = workspace(root.path());
    workspace.scan().unwrap();

    let edited = workspace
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
    assert_eq!(workspace.open_document("d-a").unwrap(), edited);
    // 索引跟着变了
    assert!(
        workspace
            .index
            .search("原来的一段", None, 50)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        workspace
            .index
            .search("改过的一段", None, 50)
            .unwrap()
            .len(),
        1
    );
    // 再扫一遍，什么都不用做
    assert_eq!(workspace.scan().unwrap().unchanged, 1);
}

#[test]
fn a_refused_change_leaves_the_file_and_the_index_alone() {
    let root = tempfile::tempdir().unwrap();
    save(root.path(), "甲.wemd", &package("d-a", "甲", "原来的一段"));
    let workspace = workspace(root.path());
    workspace.scan().unwrap();

    let error = workspace
        .edit("d-a", None, |tree| {
            update(tree, "没有这个块", BlockChange::default())
        })
        .unwrap_err();
    assert!(matches!(error, WorkspaceError::Op { .. }), "{error}");
    assert!(matches!(
        workspace.edit("没有这篇", None, |_| Ok(())).unwrap_err(),
        WorkspaceError::UnknownDoc(_)
    ));

    assert_eq!(
        Package::open(&root.path().join("甲.wemd")).unwrap(),
        package("d-a", "甲", "原来的一段")
    );
    assert_eq!(
        workspace
            .index
            .search("原来的一段", None, 50)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(workspace.scan().unwrap().unchanged, 1);
}

#[test]
fn a_change_must_be_based_on_what_the_writer_read() {
    let root = tempfile::tempdir().unwrap();
    save(root.path(), "甲.wemd", &package("d-a", "甲", "第一版"));
    let workspace = workspace(root.path());
    workspace.scan().unwrap();
    let read = hash_on_disk(root.path(), "甲.wemd");

    // 带着读到的版本，改得动
    workspace
        .edit("d-a", Some(&read), |tree| {
            insert(tree, Position::default(), paragraph("n1", "新的一段"))
        })
        .unwrap();
    assert_ne!(hash_on_disk(root.path(), "甲.wemd"), read);

    // 还拿旧版本来的，拒绝，文件不动
    let error = workspace
        .edit("d-a", Some(&read), |tree| {
            insert(tree, Position::default(), paragraph("n2", "又一段"))
        })
        .unwrap_err();
    assert!(matches!(error, WorkspaceError::Stale { .. }), "{error}");
    let on_disk = Package::open(&root.path().join("甲.wemd")).unwrap();
    assert!(on_disk.doc.get("n1").is_some());
    assert!(on_disk.doc.get("n2").is_none());
}

#[test]
fn a_new_document_is_written_indexed_and_openable() {
    let root = tempfile::tempdir().unwrap();
    let workspace = workspace(root.path());

    let opened = workspace.create("", "第一篇").unwrap();
    assert_eq!(opened.document.title, "第一篇");
    assert_eq!(opened.document.block_type, DocTree::KIND);
    assert!(opened.document.children.is_empty());
    assert!(!opened.version.is_empty());
    assert!(
        root.path().join("第一篇.wemd").exists(),
        "文件名用标题，文件在工作空间根上"
    );
    assert_eq!(workspace.index.docs().unwrap().len(), 1);
    assert_eq!(
        workspace.open_document(&opened.document.id).unwrap(),
        opened,
        "打开拿到的和刚建的一样，版本号也一样"
    );
}

#[test]
fn a_new_document_can_start_in_a_folder() {
    let root = tempfile::tempdir().unwrap();
    let workspace = workspace(root.path());

    let opened = workspace.create("资料/读书", "笔记").unwrap();
    assert!(
        root.path()
            .join("资料")
            .join("读书")
            .join("笔记.wemd")
            .exists()
    );
    assert_eq!(
        workspace.index.docs().unwrap()[0].path,
        "资料/读书/笔记.wemd"
    );
    assert_eq!(
        workspace.open_document(&opened.document.id).unwrap(),
        opened
    );
}

#[test]
fn folders_are_checked_before_anything_is_written() {
    let root = tempfile::tempdir().unwrap();
    let workspace = workspace(root.path());
    let outside = [
        "..",
        "../外面",
        "/根下",
        ".隐藏",
        "./.git/x",
        "CON",
        "资料/nul",
        "资料/COM1.txt/x",
    ];
    for folder in outside {
        assert!(
            matches!(
                workspace.create(folder, "甲"),
                Err(WorkspaceError::BadFolder { .. })
            ),
            "{folder} 应被拒绝"
        );
    }
    if cfg!(windows) {
        assert!(
            matches!(
                workspace.create("C:\\外面", "甲"),
                Err(WorkspaceError::BadFolder { .. })
            ),
            "盘符开头的路径应被拒绝"
        );
    }
    assert!(workspace.index.docs().unwrap().is_empty(), "什么都没写");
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
    let workspace = workspace(root.path());
    workspace.scan().unwrap();

    let opened = workspace.rename("d-a", None, "乙").unwrap();
    assert_eq!(opened.document.title, "乙");
    assert_eq!(opened.document.id, "d-a", "ID 不变，引用它的链接不会断");
    assert!(root.path().join("乙.wemd").exists());
    assert!(!root.path().join("甲.wemd").exists(), "旧文件不在了");
    assert_eq!(workspace.index.docs().unwrap()[0].path, "乙.wemd");
    assert_eq!(workspace.open_document("d-a").unwrap(), opened);
    assert_eq!(
        workspace.scan().unwrap().unchanged,
        1,
        "扫描认得这就是原来那一篇"
    );

    let same = workspace
        .rename("d-a", Some(&opened.version), "乙")
        .unwrap();
    assert_eq!(same, opened, "标题没变，什么都没动");
}

#[test]
fn a_new_document_with_a_taken_title_gets_a_number() {
    let root = tempfile::tempdir().unwrap();
    let workspace = workspace(root.path());
    workspace.create("", "甲").unwrap();
    workspace.create("", "甲").unwrap();

    let paths: Vec<String> = workspace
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
    let workspace = workspace(root.path());
    workspace.scan().unwrap();
    let before = workspace.open_document("d-a").unwrap();

    let moved = workspace
        .move_to("d-a", Some(&before.version), "资料")
        .unwrap();
    assert!(root.path().join("资料").join("甲.wemd").exists());
    assert!(!root.path().join("甲.wemd").exists());
    assert_eq!(workspace.index.docs().unwrap()[0].path, "资料/甲.wemd");
    assert_eq!(workspace.open_document("d-a").unwrap(), moved);

    assert_eq!(
        workspace.move_to("d-a", None, "资料").unwrap(),
        moved,
        "已经在这个文件夹里，什么都没动"
    );
    assert!(matches!(
        workspace.move_to("d-a", None, "..").unwrap_err(),
        WorkspaceError::BadFolder { .. }
    ));
}

#[test]
fn deleting_a_document_removes_its_file_and_its_rows() {
    let root = tempfile::tempdir().unwrap();
    save(root.path(), "甲.wemd", &package("d-a", "甲", "正文"));
    let workspace = workspace(root.path());
    workspace.scan().unwrap();
    let opened = workspace.open_document("d-a").unwrap();

    workspace.delete("d-a", Some(&opened.version)).unwrap();
    assert!(!root.path().join("甲.wemd").exists());
    assert!(workspace.index.docs().unwrap().is_empty());
    assert!(matches!(
        workspace.open_document("d-a").unwrap_err(),
        WorkspaceError::UnknownDoc(_)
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
    let workspace = workspace(root.path());
    workspace.scan().unwrap();
    let before = workspace.index.docs().unwrap();
    let hits_before = workspace.index.search("工具", None, 50).unwrap();

    workspace.index.clear().unwrap();
    assert!(workspace.index.docs().unwrap().is_empty(), "索引已经清空");

    workspace.scan().unwrap();
    assert_eq!(
        workspace.index.docs().unwrap(),
        before,
        "删掉索引重建之后，行和重建前一致"
    );
    assert_eq!(
        workspace.index.search("工具", None, 50).unwrap(),
        hits_before
    );
}

#[test]
fn a_copied_file_is_reported_not_adopted() {
    let root = tempfile::tempdir().unwrap();
    save(root.path(), "甲.wemd", &package("d-a", "甲", "正文"));
    let workspace = workspace(root.path());
    workspace.scan().unwrap();
    // 手工复制了一份：两个文件里是同一篇文档
    std::fs::copy(
        root.path().join("甲.wemd"),
        root.path().join("甲 - 副本.wemd"),
    )
    .unwrap();

    for _ in 0..2 {
        let scan = workspace.scan().unwrap();
        assert_eq!(scan.duplicates, vec!["甲 - 副本.wemd".to_string()]);
        assert!(scan.relocated.is_empty(), "不能把它当成改名");
        let left = workspace.index.docs().unwrap();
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

/// 改名时旧文件没删掉，或者有人复制了一份又改了副本：同一篇文档的两个文件正文不一样，
/// 也还是认登记在案的那个，不然每扫一遍索引都在两个文件之间来回改
#[test]
fn a_stale_copy_with_a_different_body_is_still_a_copy() {
    let root = tempfile::tempdir().unwrap();
    save(root.path(), "甲.wemd", &package("d-a", "甲", "正文"));
    let workspace = workspace(root.path());
    workspace.scan().unwrap();

    let mut copy = Package::open(&root.path().join("甲.wemd")).unwrap();
    copy.doc.title = "乙".to_string();
    save(root.path(), "乙.wemd", &copy);

    for _ in 0..2 {
        let scan = workspace.scan().unwrap();
        assert_eq!(scan.duplicates, vec!["乙.wemd".to_string()]);
        assert!(scan.indexed.is_empty() && scan.relocated.is_empty());
        let docs = workspace.index.docs().unwrap();
        assert_eq!(docs.len(), 1);
        assert_eq!(
            (docs[0].path.as_str(), docs[0].title.as_str()),
            ("甲.wemd", "甲")
        );
    }
}

/// Windows 上旧文件被别的程序开着删不掉，是留下这种一对文件最常见的来路
#[cfg(windows)]
#[test]
fn an_undeletable_old_file_after_a_rename_is_a_copy_not_the_document() {
    use std::os::windows::fs::OpenOptionsExt;

    let root = tempfile::tempdir().unwrap();
    let workspace = workspace(root.path());
    let created = workspace.create("", "甲").unwrap();
    let doc_id = created.document.id.clone();
    // 另一个程序开着旧文件读，不许删它
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(root.path().join("甲.wemd"))
        .unwrap();

    let renamed = workspace
        .rename(&doc_id, Some(&created.version), "乙")
        .unwrap();
    assert!(root.path().join("甲.wemd").exists(), "旧文件删不掉，还在");
    assert!(root.path().join("乙.wemd").exists());

    for _ in 0..2 {
        let scan = workspace.scan().unwrap();
        assert_eq!(scan.duplicates, vec!["甲.wemd".to_string()]);
        let docs = workspace.index.docs().unwrap();
        assert_eq!(docs.len(), 1);
        assert_eq!(
            (docs[0].path.as_str(), docs[0].title.as_str()),
            ("乙.wemd", "乙")
        );
    }
    assert_eq!(
        workspace.open_document(&doc_id).unwrap(),
        renamed,
        "打开的还是改名之后的那一版"
    );
    drop(held);
}

/// 只改大小写：在不区分大小写的文件系统上存盘覆盖的是同一个文件，删旧路径会把刚存的删掉。
/// 不比较路径字符串，区分和不区分大小写的系统上断言都成立
#[test]
fn renaming_with_a_different_case_keeps_the_document() {
    let root = tempfile::tempdir().unwrap();
    let workspace = workspace(root.path());
    let created = workspace.create("", "note").unwrap();
    let doc_id = created.document.id.clone();

    let renamed = workspace
        .rename(&doc_id, Some(&created.version), "Note")
        .unwrap();
    assert_eq!(renamed.document.title, "Note");
    assert_eq!(
        workspace.open_document(&doc_id).unwrap(),
        renamed,
        "只改大小写之后还打得开"
    );
    let files: Vec<_> = std::fs::read_dir(root.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(files.len(), 1, "磁盘上只有一个文件");
    assert_eq!(workspace.scan().unwrap().unchanged, 1);
}

#[test]
fn a_windows_device_name_as_a_title_still_saves() {
    let root = tempfile::tempdir().unwrap();
    let workspace = workspace(root.path());
    let created = workspace.create("", "NUL.txt").unwrap();
    assert!(root.path().join("NUL_.txt.wemd").exists());
    assert_eq!(
        workspace
            .open_document(&created.document.id)
            .unwrap()
            .document
            .title,
        "NUL.txt",
        "标题原样留着，只改文件名"
    );
}

#[test]
fn a_very_long_title_gets_a_file_name_that_fits_a_path() {
    let root = tempfile::tempdir().unwrap();
    let workspace = workspace(root.path());
    let title = "长".repeat(200);

    let created = workspace.create("", &title).unwrap();
    let name = std::fs::read_dir(root.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .file_name();
    assert!(name.to_string_lossy().chars().count() <= 120 + ".wemd".len());
    assert_eq!(
        workspace
            .open_document(&created.document.id)
            .unwrap()
            .document
            .title,
        title
    );
}

#[test]
fn an_asset_can_be_put_into_and_read_from_a_document() {
    let root = tempfile::tempdir().unwrap();
    let workspace = workspace(root.path());
    let created = workspace.create("", "笔记").unwrap();
    let doc_id = created.document.id.clone();

    let put = workspace
        .put_asset(
            &doc_id,
            Some(&created.version),
            PNG.to_vec(),
            Some("image/png"),
        )
        .unwrap();
    assert_eq!(put.snapshot, created, "正文没动，交回的还是这一版");
    assert_eq!(put.asset_id, AssetId::of(PNG).hex());
    assert_eq!(
        Package::open(&root.path().join("笔记.wemd"))
            .unwrap()
            .assets
            .len(),
        1,
        "资源进了包"
    );

    let asset = workspace.asset(&doc_id, &put.asset_id).unwrap();
    assert_eq!(asset.bytes, PNG);
    assert_eq!(asset.mime(), "image/png");

    // 同一份内容再放一次，不重复；扫描也不用重新打开它
    let again = workspace
        .put_asset(&doc_id, None, PNG.to_vec(), None)
        .unwrap();
    assert_eq!(again.asset_id, put.asset_id);
    assert_eq!(workspace.scan().unwrap().unchanged, 1);

    assert!(matches!(
        workspace.asset(&doc_id, &"0".repeat(32)),
        Err(WorkspaceError::UnknownAsset { .. })
    ));
    assert!(matches!(
        workspace.asset(&doc_id, "不是资源 ID"),
        Err(WorkspaceError::UnknownAsset { .. })
    ));
    // 版本旧了，拒绝，包不变
    assert!(matches!(
        workspace.put_asset(&doc_id, Some("旧的版本"), b"other".to_vec(), None),
        Err(WorkspaceError::Stale { .. })
    ));
    assert_eq!(
        Package::open(&root.path().join("笔记.wemd"))
            .unwrap()
            .assets
            .len(),
        1
    );
}
