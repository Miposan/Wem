//! Loro Spike —— 验证 Loro CRDT 作为 knowledge 存储底座的可行性
//!
//! 这是 knowledge 大重构前的技术验证（spike）。独立 example，不进 lib.rs。
//! 对照方案 `Note/knowledge_Loro方案-2026-06-26.md`，跑通 6 件事：
//!
//!   1. 统一树 CRUD（建工作区树、文档/段落/标题节点、跨文档移动、删除子树）
//!   2. 节点关联 Map 挂 LoroText 富文本 + mark 样式（方案基石）
//!   3. snapshot / update 导入导出往返（持久化）
//!   4. 两端并发编辑后 import 合并（CRDT 收敛）
//!   5. 历史版本 checkout / 回溯
//!   6. 并发模型（LoroDoc 的 Send/Sync 特性 + daemon 串行化写范式）
//!
//! 运行：`cargo run -p wem-core --example loro_spike`

use loro::{ExpandType, ExportMode, LoroDoc, LoroText, StyleConfig, StyleConfigMap, TreeID};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("====== Loro Spike：knowledge 底座验证 ======\n");

    test1_tree_crud()?;
    test2_node_richtext()?;
    test3_snapshot_roundtrip()?;
    test4_concurrent_merge()?;
    test5_history_checkout()?;
    test6_concurrency_model();

    println!("====== 全部 6 项验证通过 ======");
    Ok(())
}

// ─── 1. 统一树 CRUD ─────────────────────────────────────────

fn test1_tree_crud() -> Result<(), Box<dyn std::error::Error>> {
    println!("【1】统一树 CRUD …");

    let doc = LoroDoc::new();
    let tree = doc.get_tree("blocks");
    tree.enable_fractional_index(0); // 启用兄弟节点排序

    // 工作区根
    let root = tree.create(None)?;
    tree.get_meta(root)?.insert("block_type", "workspace")?;

    // /notes/ 文档节点（一棵子树的根）
    let notes = tree.create_at(root, 0)?;
    tree.get_meta(notes)?.insert("block_type", "document")?;
    tree.get_meta(notes)?.insert("title", "我的笔记")?;

    // notes 下的段落 + 标题
    let para = tree.create_at(notes, 0)?;
    tree.get_meta(para)?.insert("block_type", "paragraph")?;
    let heading = tree.create_at(notes, 1)?;
    tree.get_meta(heading)?.insert("block_type", "heading")?;
    tree.get_meta(heading)?.insert("level", 1_i64)?;

    // /memory/ 记忆区
    let memory = tree.create_at(root, 1)?;
    tree.get_meta(memory)?.insert("block_type", "document")?;
    tree.get_meta(memory)?.insert("title", "记忆")?;
    doc.commit();

    // 结构断言
    let root_children = tree.children(root).unwrap_or_default();
    println!("   root 子节点数 = {}（期望 2：notes + memory）", root_children.len());
    assert_eq!(root_children.len(), 2);

    // 跨"文档"移动 block：把 para 从 notes 移到 memory
    tree.mov(para, memory)?;
    doc.commit();
    let notes_n = tree.children_num(notes).unwrap_or(0);
    let memory_n = tree.children_num(memory).unwrap_or(0);
    println!("   移动后：notes 子={} memory 子={}（期望 1, 1）", notes_n, memory_n);
    assert_eq!(notes_n, 1); // 只剩 heading
    assert_eq!(memory_n, 1); // 多了 para
    assert!(tree.children(memory).unwrap_or_default().contains(&para));

    // 删除子树（para 随 memory 一并隐藏）
    tree.delete(memory)?;
    doc.commit();
    assert!(tree.is_node_deleted(&memory)?);
    println!("   删除 memory 子树成功（para 一并隐藏，非物理删除）");

    println!("   ✓ 统一树 CRUD 通过\n");
    Ok(())
}

// ─── 2. 节点关联 Map 挂 LoroText 富文本（方案基石）──────────

fn test2_node_richtext() -> Result<(), Box<dyn std::error::Error>> {
    println!("【2】节点关联 Map 挂 LoroText 富文本 …");

    let doc = LoroDoc::new();
    // mark 前必须配置样式 expand 行为
    let mut styles = StyleConfigMap::new();
    styles.insert("bold".into(), StyleConfig { expand: ExpandType::After });
    doc.config_text_style(styles);

    let tree = doc.get_tree("blocks");
    tree.enable_fractional_index(0);
    let para = tree.create(None)?;
    tree.get_meta(para)?.insert("block_type", "paragraph")?;

    // 关键：在节点关联 Map 里插入 LoroText 子容器
    let text: LoroText = tree.get_meta(para)?.insert_container("content", LoroText::new())?;
    text.insert(0, "Hello ")?;
    text.insert(6, "World")?;
    text.mark(6..11, "bold", true)?; // 把 "World" 加粗（mark 用 Range）
    doc.commit();

    let plain = text.to_string();
    println!("   纯文本 = {:?}（期望 \"Hello World\"）", plain);
    assert_eq!(plain, "Hello World");

    let delta = text.to_delta();
    println!("   富文本 delta = {:?}", delta); // 应含 {insert:"World", attributes:{bold:true}}

    println!("   ✓ 节点挂富文本通过（方案基石成立）\n");
    Ok(())
}

// ─── 3. snapshot / update 往返（持久化）─────────────────────

fn test3_snapshot_roundtrip() -> Result<(), Box<dyn std::error::Error>> {
    println!("【3】snapshot / update 导入导出往返 …");

    let doc = LoroDoc::new();
    let tree = doc.get_tree("blocks");
    tree.enable_fractional_index(0);
    let n = tree.create(None)?;
    tree.get_meta(n)?.insert("block_type", "document")?;
    let _ = tree.get_meta(n)?.insert_container("title_text", LoroText::new())?;
    doc.get_tree("blocks")
        .get_meta(n)?
        .get_or_create_container("title_text", LoroText::new())?
        .insert(0, "持久化测试")?;
    doc.commit();

    let snap: Vec<u8> = doc.export(ExportMode::Snapshot)?;
    println!("   snapshot 字节数 = {}", snap.len());

    // snapshot 之后再编辑，产出增量 update
    doc.get_tree("blocks")
        .get_meta(n)?
        .get_or_create_container("title_text", LoroText::new())?
        .insert(0, "增量")?;
    doc.commit();
    let upd: Vec<u8> = doc.export(ExportMode::all_updates())?;
    println!("   all_updates 字节数 = {}", upd.len());

    // 从 snapshot 重建（模拟冷启动加载）
    let restored = LoroDoc::from_snapshot(&snap)?;
    println!("   从 snapshot 恢复 = {:?}（期望 \"持久化测试\"）", snapshot_text(&restored, n));

    // 回放增量 update
    restored.import(&upd)?;
    println!("   import 增量后 = {:?}（期望 \"增量持久化测试\"）", snapshot_text(&restored, n));

    // 两端状态必须收敛一致
    assert_eq!(doc.get_deep_value(), restored.get_deep_value());
    println!("   ✓ snapshot/update 往返通过，两端状态一致\n");
    Ok(())
}

/// 取某节点 title_text 子容器的纯文本（不存在返回空串）
fn snapshot_text(doc: &LoroDoc, n: TreeID) -> String {
    doc.get_tree("blocks")
        .get_meta(n)
        .ok()
        .and_then(|m| m.get_or_create_container("title_text", LoroText::new()).ok())
        .map(|t| t.to_string())
        .unwrap_or_default()
}

// ─── 4. 两端并发编辑后 CRDT 合并 ────────────────────────────

fn test4_concurrent_merge() -> Result<(), Box<dyn std::error::Error>> {
    println!("【4】两端并发编辑后 CRDT 合并 …");

    // 初始 docA：一棵带富文本段落的树
    let doc_a = LoroDoc::new();
    let tree_a = doc_a.get_tree("blocks");
    tree_a.enable_fractional_index(1); // 多端启用 jitter
    let para = tree_a.create(None)?;
    tree_a.get_meta(para)?.insert("block_type", "paragraph")?;
    let _ = tree_a.get_meta(para)?.insert_container("content", LoroText::new())?;
    doc_a
        .get_tree("blocks")
        .get_meta(para)?
        .get_or_create_container("content", LoroText::new())?
        .insert(0, "原始文本")?;
    doc_a.commit();

    // docB 从 docA 的 snapshot fork：同一起点，不同 PeerID
    let snap = doc_a.export(ExportMode::Snapshot)?;
    let doc_b = LoroDoc::from_snapshot(&snap)?;
    let vv_sync = doc_a.oplog_vv(); // 同步起点版本向量

    // 并发：A 在末尾追加，B 在开头插入（同一段文本的不同位置）
    doc_a
        .get_tree("blocks")
        .get_meta(para)?
        .get_or_create_container("content", LoroText::new())?
        .insert(doc_a.get_tree("blocks").get_meta(para)?
            .get_or_create_container("content", LoroText::new())?
            .len_unicode(), " ← A 追加")?;
    doc_a.commit();
    doc_b
        .get_tree("blocks")
        .get_meta(para)?
        .get_or_create_container("content", LoroText::new())?
        .insert(0, "B 插入 → ")?;
    doc_b.commit();

    // 互传自同步点之后的增量
    let upd_a = doc_a.export(ExportMode::updates(&vv_sync))?;
    let upd_b = doc_b.export(ExportMode::updates(&vv_sync))?;
    doc_a.import(&upd_b)?;
    doc_b.import(&upd_a)?;

    let str_a = doc_a
        .get_tree("blocks")
        .get_meta(para)?
        .get_or_create_container("content", LoroText::new())?
        .to_string();
    let str_b = doc_b
        .get_tree("blocks")
        .get_meta(para)?
        .get_or_create_container("content", LoroText::new())?
        .to_string();
    println!("   A 合并后 = {:?}", str_a);
    println!("   B 合并后 = {:?}", str_b);

    assert_eq!(str_a, str_b); // CRDT 强最终一致：两端收敛
    assert!(str_a.contains("B 插入") && str_a.contains("A 追加") && str_a.contains("原始文本"));
    println!("   ✓ 两端并发编辑合并收敛，双方编辑都保留\n");
    Ok(())
}

// ─── 5. 历史版本 checkout / 回溯 ────────────────────────────

fn test5_history_checkout() -> Result<(), Box<dyn std::error::Error>> {
    println!("【5】历史版本 checkout …");

    let doc = LoroDoc::new();
    let tree = doc.get_tree("blocks");
    tree.enable_fractional_index(0);
    let n = tree.create(None)?;
    tree.get_meta(n)?.insert("block_type", "document")?;
    let _ = tree.get_meta(n)?.insert_container("content", LoroText::new())?;
    doc.get_tree("blocks")
        .get_meta(n)?
        .get_or_create_container("content", LoroText::new())?
        .insert(0, "v1")?;
    doc.commit();

    let v1 = doc.state_frontiers();
    doc.get_tree("blocks")
        .get_meta(n)?
        .get_or_create_container("content", LoroText::new())?
        .insert(2, " v2")?; // → "v1 v2"
    doc.commit();
    let v2 = doc.state_frontiers();

    // 回到 v1（进入 detached 模式，只读）
    doc.checkout(&v1)?;
    let s1 = doc
        .get_tree("blocks")
        .get_meta(n)?
        .get_or_create_container("content", LoroText::new())?
        .to_string();
    println!("   checkout v1 = {:?}（期望 \"v1\"）", s1);
    assert_eq!(s1, "v1");

    // 回到最新 v2
    doc.checkout(&v2)?;
    let s2 = doc
        .get_tree("blocks")
        .get_meta(n)?
        .get_or_create_container("content", LoroText::new())?
        .to_string();
    println!("   checkout v2 = {:?}（期望 \"v1 v2\"）", s2);
    assert_eq!(s2, "v1 v2");

    println!("   ✓ 历史版本回溯通过\n");
    Ok(())
}

// ─── 6. 并发模型（LoroDoc Send/Sync + daemon 串行化范式）────

fn test6_concurrency_model() {
    println!("【6】并发模型：LoroDoc Send/Sync + daemon 串行化写范式 …");

    // 编译期验证。若 LoroDoc 不 Send/Sync 则编译失败——决定 daemon 用 Mutex 还是 actor。
    fn assert_send<T: Send>() {}
    fn assert_sync<T: Sync>() {}
    assert_send::<LoroDoc>();
    assert_sync::<LoroDoc>();
    println!("   LoroDoc: Send + Sync ✓（可 Arc 跨线程共享，但内部非无锁，写须串行化）");

    // 演示 daemon 范式：Mutex 包裹单权威 Doc，多任务串行写
    use std::sync::{Arc, Mutex};
    let doc = Arc::new(Mutex::new(LoroDoc::new()));
    let mut handles = vec![];
    for i in 0..4_i64 {
        let doc = Arc::clone(&doc);
        handles.push(std::thread::spawn(move || {
            let doc = doc.lock().unwrap();
            let tree = doc.get_tree("blocks");
            let n = tree.create(None).unwrap();
            tree.get_meta(n).unwrap().insert("from_thread", i).unwrap();
            doc.commit();
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let doc = doc.lock().unwrap();
    let count = doc.get_tree("blocks").nodes().len();
    println!("   4 线程经 Mutex 串行写入后节点数 = {}（期望 4）", count);
    assert_eq!(count, 4);

    println!("   ✓ 并发模型验证通过：Mutex 串行化可行（daemon 单权威 Doc 范式成立）\n");
}
