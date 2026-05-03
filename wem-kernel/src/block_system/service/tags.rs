//! 标签服务 — #tag 提取与查询

use std::collections::HashMap;

use crate::error::AppError;
use crate::repo::init::Db;

#[derive(Debug, serde::Serialize)]
pub struct TagInfo {
    pub name: String,
    pub count: i64,
}

#[derive(Debug, serde::Serialize)]
pub struct TagDoc {
    pub id: String,
    pub title: String,
    pub icon: Option<String>,
}

/// 从文本中提取 #tag
pub fn extract_tags(text: &str) -> Vec<String> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"(?:^|[\s（(])#([a-zA-Z一-鿿][\w一-鿿-]*)").unwrap());
    re.captures_iter(text)
        .filter_map(|c| c.get(1).map(|m| m.as_str().to_string()))
        .collect()
}

/// 更新某个 block 关联的标签（接受 &Connection，用于事务内调用）
pub fn update_tags_for_block_inner(
    conn: &rusqlite::Connection,
    block_id: &str,
    document_id: &str,
    content: &str,
) -> Result<(), AppError> {
    conn.execute("DELETE FROM tags WHERE block_id = ?1", rusqlite::params![block_id])
        .map_err(|e| AppError::Internal(e.to_string()))?;

    let tags = extract_tags(content);
    for tag in tags {
        conn.execute(
            "INSERT OR IGNORE INTO tags (name, block_id, document_id) VALUES (?1, ?2, ?3)",
            rusqlite::params![tag, block_id, document_id],
        ).map_err(|e| AppError::Internal(e.to_string()))?;
    }
    Ok(())
}

/// 更新某个 block 关联的标签（接受 Db）
pub fn update_tags_for_block(db: &Db, block_id: &str, document_id: &str, content: &str) -> Result<(), AppError> {
    let conn = crate::repo::init::lock_db(db);
    update_tags_for_block_inner(&conn, block_id, document_id, content)
}

/// 列出所有标签及使用次数
pub fn list_tags(db: &Db) -> Result<Vec<TagInfo>, AppError> {
    let conn = crate::repo::init::lock_db(db);
    let mut stmt = conn.prepare(
        "SELECT name, COUNT(DISTINCT document_id) as cnt FROM tags GROUP BY name ORDER BY cnt DESC"
    )?;
    let results = stmt.query_map([], |row| {
        Ok(TagInfo { name: row.get(0)?, count: row.get(1)? })
    })?;
    results.collect::<Result<Vec<_>, _>>().map_err(|e| AppError::Internal(e.to_string()))
}

/// 按标签查文档
pub fn get_documents_by_tag(db: &Db, tag: &str) -> Result<Vec<TagDoc>, AppError> {
    let conn = crate::repo::init::lock_db(db);
    let mut stmt = conn.prepare(
        r#"
        SELECT DISTINCT doc.id, COALESCE(CAST(doc.content AS TEXT), '') AS title, doc.properties
        FROM tags t
        JOIN blocks doc ON t.document_id = doc.id
        WHERE t.name = ?1 AND doc.status = 'normal'
        ORDER BY doc.modified DESC
        "#
    )?;
    let results = stmt.query_map(rusqlite::params![tag], |row| {
        let id: String = row.get(0)?;
        let title: String = row.get(1)?;
        let props_str: String = row.get(2)?;
        let props: HashMap<String, String> = serde_json::from_str(&props_str).unwrap_or_default();
        let icon = props.get("icon").cloned();
        Ok(TagDoc { id, title, icon })
    })?;
    results.collect::<Result<Vec<_>, _>>().map_err(|e| AppError::Internal(e.to_string()))
}
