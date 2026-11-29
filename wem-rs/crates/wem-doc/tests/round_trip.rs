//! 往返与真实样本：一个含多级标题、列表、代码块、图片、未知字段和未知块类型的包，
//! 落盘、读、写回、再读，两次解析结果等价，条目一个字节都不差。
//!
//! 样本按现有 wemd 的落盘结构手工拼：清单一行、正文规范形式、资源在 assets/ 下按内容
//! 哈希命名、别的工具的条目原样放在包里。

use std::io::{Cursor, Write};
use std::path::PathBuf;

use wem_doc::{AssetId, Document};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, DateTime, ZipWriter};

/// 一寸见方的 PNG，当作附件。
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89\x00\x00\x00\nIDATx\x9cc\x00\x01\x00\x00\x05\x00\x01\r\n-\xb4\x00\x00\x00\x00IEND\xaeB\x60\x82";

/// 图片在包里的 ID：内容是上面那份 PNG。
const ASSET: &str = "9f2c7b04d1e6a3c85b0f7d2e4a69c1b3";

/// 样本的正文，规范形式：一个块一行，键先 id 和 type，其余按键名排序，children 在最后。
const BODY: &str = r#"{"id":"20261201090000-d0c0000","type":"doc","title":"工具系统笔记","x-tool":"kanban 0.3","children":[
  {"id":"20261201090001-h100000","type":"heading","content":"工具系统","level":1},
  {"id":"20261201090002-p100000","type":"paragraph","content":"工具来自内置和 MCP 两类。"},
  {"id":"20261201090003-h200000","type":"heading","content":"内置工具","level":2},
  {"id":"20261201090004-h300000","type":"heading","content":"命令的执行","level":3},
  {"id":"20261201090005-l100000","type":"list","ordered":false,"children":[
    {"id":"20261201090006-i100000","type":"list_item","content":"第一项"},
    {"id":"20261201090007-i100001","type":"list_item","checked":true,"content":"第二项"}
  ]},
  {"id":"20261201090008-c100000","type":"code_block","content":"fn main() {\n    println!(\"你好\");\n}","language":"rust"},
  {"id":"20261201090009-m100000","type":"image","ref":"9f2c7b04d1e6a3c85b0f7d2e4a69c1b3","width":480},
  {"id":"20261201090010-k100000","type":"kanban","columns":5,"content":"看板","x-owner":{"name":"小明"}}
]}
"#;

/// 手工打一个包：给的条目按顺序写进去。
fn pack(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Stored)
        .last_modified_time(DateTime::default_for_write())
        .unix_permissions(0o644);
    for (name, bytes) in entries {
        zip.start_file(*name, options)
            .expect("条目写进内存不会失败");
        zip.write_all(bytes).expect("条目写进内存不会失败");
    }
    zip.finish().expect("打包到内存不会失败").into_inner()
}

/// 样本包：清单、正文、一张图，外加别的工具写进来的一条。
fn sample() -> Vec<u8> {
    pack(&[
        (
            "manifest.json",
            br#"{"format":1,"text":"doc.json"}"#.as_slice(),
        ),
        ("doc.json", BODY.as_bytes()),
        ("assets/9f2c7b04d1e6a3c85b0f7d2e4a69c1b3.png", PNG),
        ("notes/readme.txt", "另一工具写的".as_bytes()),
    ])
}

/// 包里的条目，按顺序：名字和内容。
fn entries(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).expect("刚写出来的包读得回来");
    let mut read = Vec::with_capacity(archive.len());
    for index in 0..archive.len() {
        let mut file = archive.by_index(index).expect("条目读得出来");
        let mut buffer = Vec::new();
        std::io::copy(&mut file, &mut buffer).expect("条目读得出来");
        read.push((file.name().to_string(), buffer));
    }
    read
}

#[test]
fn a_sample_note_reads_writes_and_reads_back_unchanged() {
    // 临时目录要活到测试结束：随作用域删掉
    let dir = tempfile::tempdir().expect("临时目录建不出来");
    let first = dir.path().join("笔记.wemd");
    std::fs::write(&first, sample()).expect("样本写得进临时目录");

    let document = Document::open(&first).expect("样本读得出来");
    let second = dir.path().join("写回.wemd");
    document.save(&second).expect("文档存得下来");
    let again = Document::open(&second).expect("写回的文档读得出来");
    assert_eq!(again, document, "写回再读，结构变了");

    let written = std::fs::read(&second).expect("写回的文件读得回来");
    assert_eq!(
        entries(&written),
        entries(&sample()),
        "写回时条目丢了或变了：清单、正文、资源、别的工具的条目都该原样带回去"
    );
}

#[test]
fn the_queries_see_what_the_sample_says() {
    let document = Document::from_bytes(&sample()).expect("样本读得出来");

    assert_eq!(document.id(), "20261201090000-d0c0000");
    assert_eq!(document.title(), "工具系统笔记");
    assert_eq!(
        document
            .props()
            .get("x-tool")
            .and_then(|value| value.as_str()),
        Some("kanban 0.3"),
        "根上的未知字段要留着"
    );

    let outline: Vec<(&str, Option<u8>)> = document
        .headings()
        .iter()
        .map(|block| (block.id.as_str(), block.heading_level()))
        .collect();
    assert_eq!(
        outline,
        vec![
            ("20261201090001-h100000", Some(1)),
            ("20261201090003-h200000", Some(2)),
            ("20261201090004-h300000", Some(3)),
        ]
    );

    let list = document
        .block("20261201090005-l100000")
        .expect("列表在文档里");
    assert_eq!(list.block_type.as_str(), "list");
    assert_eq!(
        document.position("20261201090005-l100000"),
        Some([4].as_slice())
    );
    assert_eq!(
        document.block_at(&[4, 1]).map(|block| block.id.as_str()),
        Some("20261201090007-i100001"),
        "按位置取到的就是文件里那个位置的块"
    );
    let subtree: Vec<&str> = document
        .subtree("20261201090005-l100000")
        .expect("列表在文档里")
        .map(|block| block.id.as_str())
        .collect();
    assert_eq!(
        subtree,
        vec![
            "20261201090005-l100000",
            "20261201090006-i100000",
            "20261201090007-i100001"
        ]
    );

    let image = document
        .block("20261201090009-m100000")
        .expect("图片块在文档里");
    let asset = AssetId::from_hex(image.reference.as_deref().expect("图片块有 ref"))
        .expect("ref 是资源 ID");
    assert_eq!(asset.as_str(), ASSET);
    assert_eq!(
        document.asset(&asset).map(|asset| asset.bytes.as_slice()),
        Some(PNG),
        "图片的字节按 ID 取得回来"
    );
    assert_eq!(document.assets().len(), 1);

    let unknown = document
        .block("20261201090010-k100000")
        .expect("看板块在文档里");
    assert_eq!(
        unknown.block_type.as_str(),
        "kanban",
        "认不出的类型原样留着"
    );
    assert_eq!(
        unknown
            .props
            .get("columns")
            .and_then(|value| value.as_u64()),
        Some(5)
    );
    assert_eq!(
        document.unrecognized().entries.len(),
        1,
        "别的工具的条目留在认不出的部分里"
    );
}

#[test]
fn a_document_with_ten_thousand_blocks_round_trips() {
    let blocks: Vec<String> = (0..10_000)
        .map(|index| {
            format!(
                "  {{\"id\":\"b{index}\",\"type\":\"paragraph\",\"content\":\"第 {index} 段\"}}"
            )
        })
        .collect();
    let body = format!(
        "{{\"id\":\"big\",\"type\":\"doc\",\"title\":\"长文\",\"children\":[\n{}\n]}}\n",
        blocks.join(",\n")
    );
    let bytes = pack(&[
        (
            "manifest.json",
            br#"{"format":1,"text":"doc.json"}"#.as_slice(),
        ),
        ("doc.json", body.as_bytes()),
    ]);
    let document = Document::from_bytes(&bytes).expect("长文读得出来");
    assert_eq!(document.iter().count(), 10_000);
    let again = Document::from_bytes(&document.to_bytes().expect("写到内存不会失败"))
        .expect("写回的长文读得回来");
    assert_eq!(again, document);
}

// ─── 真实样本 ─────────────────────────────────────────────────────
//
// tests/samples/ 下的五个包由 wem-knowledge 的包实现导出（Package::save）：多级标题、
// 列表、代码块、图片、未知字段与未知块类型各一份。它们代表现有实现真正落盘的字节。

const REAL: [&str; 5] = ["headings", "list", "code", "image", "unknown"];

fn real_sample(name: &str) -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/samples")
        .join(format!("{name}.wemd"));
    std::fs::read(&path).unwrap_or_else(|error| panic!("读不到样本 {}: {error}", path.display()))
}

#[test]
fn every_real_sample_survives_a_round_trip() {
    for name in REAL {
        let original = real_sample(name);
        let document = Document::from_bytes(&original)
            .unwrap_or_else(|error| panic!("{name} 读不出来: {error}"));
        let written = document
            .to_bytes()
            .unwrap_or_else(|error| panic!("{name} 写不回去: {error}"));
        let again = Document::from_bytes(&written)
            .unwrap_or_else(|error| panic!("{name} 写回之后读不出来: {error}"));
        assert_eq!(again, document, "{name} 写回再读，结构变了");
        assert_eq!(
            entries(&written),
            entries(&original),
            "{name} 写回时条目变了：规范形式或条目顺序和现有实现不一致"
        );
    }
}

#[test]
fn the_real_unknown_sample_keeps_what_we_cannot_read() {
    let document = Document::from_bytes(&real_sample("unknown")).expect("样本读得出来");
    assert_eq!(
        document
            .props()
            .get("x-tool")
            .and_then(|value| value.as_str()),
        Some("kanban 0.3")
    );
    assert_eq!(
        document
            .props()
            .get("tags")
            .and_then(|value| value.as_array())
            .map(Vec::len),
        Some(2)
    );
    let kanban = document
        .block("20261201094001-unkn002")
        .expect("看板块在文档里");
    assert_eq!(kanban.block_type.as_str(), "kanban", "认不出的类型原样留着");
    assert_eq!(
        kanban.props.get("columns").and_then(|value| value.as_u64()),
        Some(5)
    );
    assert_eq!(
        kanban
            .props
            .get("x-owner")
            .and_then(|value| value.get("name"))
            .and_then(|value| value.as_str()),
        Some("小明")
    );
}

#[test]
fn the_real_image_sample_hands_out_the_picture() {
    let document = Document::from_bytes(&real_sample("image")).expect("样本读得出来");
    let image = document
        .block("20261201093001-imag002")
        .expect("图片块在文档里");
    let asset = AssetId::from_hex(image.reference.as_deref().expect("图片块有 ref"))
        .expect("ref 是资源 ID");
    assert_eq!(
        document.asset(&asset).map(|asset| asset.bytes.as_slice()),
        Some(PNG),
        "图片的字节按 ID 取得回来"
    );
}
