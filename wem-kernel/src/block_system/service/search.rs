//! 搜索服务 — 基于 SQLite FTS5

use crate::error::AppError;
use crate::repo::init::Db;

#[derive(Debug, serde::Serialize)]
pub struct SearchResult {
    pub id: String,
    pub title: String,
    pub icon: Option<String>,
    pub snippet: String,
}

/// 转义 FTS5 查询：只保留安全字符，加 * 后缀做前缀匹配，多词 AND
fn escape_fts_query(input: &str) -> String {
    let words: Vec<&str> = input
        .split_whitespace()
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() {
        return String::new();
    }
    words
        .iter()
        .map(|w| {
            let safe: String = w.chars()
                .filter(|c| c.is_alphanumeric() || ('\u{4e00}'..='\u{9fff}').contains(c))
                .collect();
            if safe.is_empty() { String::new() } else { format!("{}*", safe) }
        })
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// 全量重建 FTS 索引（管理接口按需调用）
pub fn rebuild_index(db: &Db) -> Result<(), AppError> {
    let conn = crate::repo::init::lock_db(db);

    conn.execute("DELETE FROM blocks_fts", [])
        .map_err(|e| AppError::Internal(format!("清空 FTS 失败: {}", e)))?;
    conn.execute(
        r#"INSERT INTO blocks_fts(block_id, document_id, content)
           SELECT id, document_id, COALESCE(CAST(content AS TEXT), '')
           FROM blocks WHERE status = 'normal'"#,
        [],
    ).map_err(|e| AppError::Internal(format!("填充 FTS 失败: {}", e)))?;

    tracing::info!("FTS index rebuilt");
    Ok(())
}

pub fn search(db: &Db, query: &str) -> Result<Vec<SearchResult>, AppError> {
    let fts_query = escape_fts_query(query);
    if fts_query.is_empty() {
        return Ok(Vec::new());
    }

    let conn = crate::repo::init::lock_db(db);

    let sql = r#"
        SELECT
            doc.id,
            COALESCE(CAST(doc.content AS TEXT), '') AS title,
            doc.properties,
            (
                SELECT COALESCE(snippet(blocks_fts, 2, '⟨', '⟩', '...', 20), '')
                FROM blocks_fts
                WHERE blocks_fts.document_id = doc.id AND blocks_fts MATCH ?1
                LIMIT 1
            ) AS snippet
        FROM blocks doc
        WHERE doc.status = 'normal'
          AND doc.id = doc.document_id
          AND doc.id IN (
              SELECT DISTINCT document_id FROM blocks_fts WHERE blocks_fts MATCH ?1
          )
        ORDER BY
            CASE WHEN COALESCE(CAST(doc.content AS TEXT), '') LIKE '%' || ?2 || '%' THEN 0 ELSE 1 END,
            doc.modified DESC
        LIMIT 30
    "#;

    let raw_query = query.trim();

    let mut stmt = conn.prepare(sql)
        .map_err(|e| AppError::Internal(format!("搜索准备失败: {}", e)))?;
    let results = stmt.query_map(rusqlite::params![fts_query, raw_query], |row| {
        let id: String = row.get(0)?;
        let title: String = row.get(1)?;
        let props_str: String = row.get(2)?;
        let snippet: String = row.get(3)?;

        let props: std::collections::HashMap<String, String> =
            serde_json::from_str(&props_str).unwrap_or_default();
        let icon = props.get("icon").cloned();

        Ok(SearchResult { id, title, icon, snippet })
    })
    .map_err(|e| AppError::Internal(format!("搜索执行失败: {}", e)))?;

    results.collect::<Result<Vec<_>, _>>().map_err(|e| AppError::Internal(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::init::tests::init_test_db;

    fn insert_doc(conn: &rusqlite::Connection, id: &str, content: &str) {
        conn.execute(
            "INSERT INTO blocks (id, parent_id, document_id, position, block_type, content, properties, version, status, schema_version, author, encrypted, created, modified)
             VALUES (?1, ?1, ?1, 'a1', '{\"type\":\"document\"}', ?2, '{}', 1, 'normal', 1, 'system', 0, '2026-01-01', '2026-01-01')",
            rusqlite::params![id, content],
        ).unwrap();
        conn.execute(
            "INSERT INTO blocks_fts(block_id, document_id, content) VALUES (?1, ?1, ?2)",
            rusqlite::params![id, content],
        ).unwrap();
    }

    #[test]
    fn test_fts_basic() {
        let db = init_test_db();
        let conn = crate::repo::init::lock_db(&db);
        insert_doc(&conn, "doc1", "Rust Programming");
        drop(conn);

        let results = search(&db, "Rust").unwrap();
        assert!(!results.is_empty());
        assert_eq!(results[0].title, "Rust Programming");
        assert!(results[0].snippet.contains("⟨Rust⟩"));
    }

    #[test]
    fn test_fts_multi_word_and() {
        let db = init_test_db();
        let conn = crate::repo::init::lock_db(&db);
        insert_doc(&conn, "doc1", "Rust Programming Guide");
        insert_doc(&conn, "doc2", "Rust Overview");
        drop(conn);

        let results = search(&db, "Rust Programming").unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].id, "doc1");
    }

    #[test]
    fn test_fts_rebuild() {
        let db = init_test_db();
        let conn = crate::repo::init::lock_db(&db);
        insert_doc(&conn, "doc1", "Rebuild Test");
        // 删掉 FTS 行模拟索引丢失
        conn.execute("DELETE FROM blocks_fts", []).unwrap();
        drop(conn);

        // blocks 表有数据，FTS 空 → rebuild 从 blocks 重建
        rebuild_index(&db).unwrap();

        let results = search(&db, "Rebuild").unwrap();
        assert!(!results.is_empty());
    }
}
