//! SqliteStore 单元测试（独立文件，覆盖 position / blocks / documents）

use wem_protocol::knowledge::{Block, BlockProperties, BlockType, Document};

use super::SqliteStore;
use crate::knowledge::storage::{BlockStore, DocumentStore, StoreError};
use crate::repo::init_memory_db;

// ─── 测试工厂 ────────────────────────────────────────────────────

fn doc(id: &str) -> Document {
    Document {
        doc_id: id.to_string(),
        title: id.to_string(),
        icon: None,
        file_ids: Vec::new(),
        tags: Vec::new(),
        parent_doc_id: None,
        created: "0".into(),
        modified: "0".into(),
        author: "test".into(),
        permission: None,
    }
}

fn block(id: &str, content: &str) -> Block {
    Block {
        block_id: id.to_string(),
        block_type: BlockType::Paragraph,
        properties: BlockProperties::new(),
        content: Some(content.to_string()),
        ref_id: None,
        indent: 0,
        doc_id: "d1".into(),
        created: "0".into(),
        modified: "0".into(),
        author: "test".into(),
    }
}

fn mid(lo: &str, hi: &str) -> String {
    super::position::mid_position(lo, Some(hi))
}

// ─── position（分数排序）─────────────────────────────────────────

/// mid_position 必须产出严格落在 (lo, hi) 之间的值
#[test]
fn mid_position_strictly_between() {
    // 一般情况：取共享前缀后首字节中点
    let m = mid("a", "c");
    assert!(m.as_str() > "a" && m.as_str() < "c", "{m}");
    // lo 是 hi 的前缀（#1 修复的核心：insert-before-first-block）
    let m = mid("a", "a0");
    assert!(m.as_str() > "a" && m.as_str() < "a0", "mid(\"a\",\"a0\")={m} 应在两者之间");
    // 前缀 + 长后缀
    let m = mid("a0", "a0n");
    assert!(m.as_str() > "a0" && m.as_str() < "a0n", "mid(\"a0\",\"a0n\")={m}");
    // 首字节相邻（递归 grow）
    let m = mid("a0", "a1");
    assert!(m.as_str() > "a0" && m.as_str() < "a1", "mid(\"a0\",\"a1\")={m}");
    // 相邻 + 尾部（此前会产出 < lo 的值）
    let m = mid("a0z", "a1a");
    assert!(m.as_str() > "a0z" && m.as_str() < "a1a", "mid(\"a0z\",\"a1a\")={m}");
}

/// 连续中点插入保持线性序（模拟 create_block + move_block 反复插入）
#[test]
fn mid_position_chain_stays_sorted() {
    let mut seq: Vec<String> = vec!["a0".to_string()];
    // 反复在首元素前插入（lo 默认 "a"）
    for _ in 0..20 {
        let m = mid("a", seq.first().map(String::as_str).unwrap());
        seq.insert(0, m);
    }
    // 反复在末尾后插入
    for _ in 0..20 {
        let m = super::position::mid_position(seq.last().map(String::as_str).unwrap(), None);
        seq.push(m);
    }
    let mut sorted = seq.clone();
    sorted.sort();
    assert_eq!(seq, sorted, "连续中点插入后应保持线性序");
}

// ─── blocks ─────────────────────────────────────────────────────

/// replace_doc_blocks 原子替换：含空块、二次替换、ID 保持
#[test]
fn replace_doc_blocks_swaps_whole_doc() {
    let store = SqliteStore::new(init_memory_db());
    store.create_document(&doc("d1")).unwrap();

    store
        .replace_doc_blocks("d1", &[block("b1", "段落一"), block("b2", ""), block("b3", "段落二")])
        .unwrap();
    let got = store.list_blocks("d1").unwrap();
    assert_eq!(got.len(), 3);
    assert_eq!(got[0].block_id, "b1");
    assert_eq!(got[1].content.as_deref(), Some(""), "空块（空行）应保留");
    assert_eq!(got[2].block_id, "b3");

    // 二次替换：旧块全清，新块就位
    store.replace_doc_blocks("d1", &[block("b4", "新")]).unwrap();
    let got = store.list_blocks("d1").unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].block_id, "b4");
    assert_eq!(got[0].content.as_deref(), Some("新"));
}

/// create_block_at：定位创建（after/before）与定位目标校验
#[test]
fn create_block_at_positions_and_validates() {
    let store = SqliteStore::new(init_memory_db());
    store.create_document(&doc("d1")).unwrap();

    store.create_block(&block("b1", "一")).unwrap();
    store.create_block(&block("b2", "二")).unwrap();

    // after=b1：插在 b1 与 b2 之间
    let b15 = block("b15", "中");
    let created = store.create_block_at(&b15, Some("b1"), None).unwrap();
    let got = store.list_blocks("d1").unwrap();
    assert_eq!(
        vec!["b1", "b15", "b2"],
        got.iter().map(|b| b.block_id.as_str()).collect::<Vec<_>>()
    );
    // 返回的就是落库后的最终块（与回读一致）
    let reread = store.get_block("d1", "b15").unwrap().unwrap();
    assert_eq!(created.block_id, reread.block_id);

    // before=b1：插到最前
    let b05 = block("b05", "首");
    store.create_block_at(&b05, None, Some("b1")).unwrap();
    let got = store.list_blocks("d1").unwrap();
    assert_eq!(got[0].block_id, "b05");

    // 定位目标不存在 → 整单失败，不残留
    let err = store.create_block_at(&block("bx", "孤儿"), Some("ghost"), None);
    assert!(matches!(err, Err(StoreError::BlockNotFound(_))));
    assert!(store.get_block("d1", "bx").unwrap().is_none(), "失败时不应落库");
}

// ─── documents ──────────────────────────────────────────────────

/// move_document 防环（#13/#6 修复）
#[test]
fn move_document_rejects_cycle() {
    let store = SqliteStore::new(init_memory_db());
    let a = doc("a");
    let mut b = doc("b");
    b.parent_doc_id = Some("a".into());
    store.create_document(&a).unwrap();
    store.create_document(&b).unwrap();
    // 把 a 移到自己的子孙 b 下 → 成环，应拒绝
    let err = store.move_document("a", Some("b"));
    assert!(err.is_err(), "移动到子孙下应被拒绝");
    // 把 b 移到不存在的父 → ParentNotFound
    let err = store.move_document("b", Some("ghost"));
    assert!(matches!(err, Err(StoreError::ParentNotFound(_))));
}
