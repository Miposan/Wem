//! Agent Session 数据访问层
//!
//! 持久化 AI 对话会话和消息到 SQLite。
//! 与 block_repo 遵循相同模式：接收 `&Connection`，加锁由调用方负责。

use rusqlite::{params, Connection};

use crate::agent::provider::Message;
use crate::agent::session::{AgentConfig, SessionSummary};

// ─── Session CRUD ──────────────────────────────────────────────────

/// 插入一条会话记录
pub fn insert_session(
    conn: &Connection,
    id: &str,
    config: &AgentConfig,
    created_at: &str,
) -> Result<(), rusqlite::Error> {
    conn.execute(
        "INSERT INTO agent_sessions (id, model, temperature, max_context_tokens, system_prompt, working_dir, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
        params![
            id,
            config.model,
            config.temperature,
            config.max_context_tokens,
            config.system_prompt_override,
            config.working_dir.to_string_lossy().to_string(),
            created_at,
        ],
    )?;
    Ok(())
}

/// 删除会话及其所有消息（CASCADE）
pub fn delete_session(conn: &Connection, id: &str) -> Result<(), rusqlite::Error> {
    conn.execute("DELETE FROM agent_sessions WHERE id = ?1", params![id])?;
    Ok(())
}

/// 加载所有会话的 (id, config, created_at)
pub fn list_sessions(conn: &Connection) -> Result<Vec<(String, AgentConfig, String)>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT id, model, temperature, max_context_tokens, system_prompt, working_dir, created_at FROM agent_sessions ORDER BY updated_at DESC",
    )?;
    let rows = stmt.query_map([], |row| {
        let id: String = row.get(0)?;
        let model: String = row.get(1)?;
        let temperature: f32 = row.get(2)?;
        let max_context_tokens: Option<u32> = row.get(3)?;
        let system_prompt: Option<String> = row.get(4)?;
        let working_dir: String = row.get(5)?;
        let created_at: String = row.get(6)?;
        let config = AgentConfig {
            model,
            temperature,
            max_context_tokens,
            allowed_tools: vec![],
            system_prompt_override: system_prompt,
            working_dir: std::path::PathBuf::from(working_dir),
        };
        Ok((id, config, created_at))
    })?;
    rows.collect()
}

/// 列出会话摘要（id + 标题 + 时间 + 消息数 + 工作空间），按 updated_at DESC。
/// 标题取首条 user 消息的文本；无 user 消息则标"(空会话)"。
///
/// `workspace` 过滤：None = 返回全部；Some(path) = 只返回该工作空间的会话
/// （主 agent 全局 session 的 working_dir 为空，不会被项目级过滤命中）。
pub fn list_session_summaries(
    conn: &Connection,
    workspace: Option<&str>,
) -> Result<Vec<SessionSummary>, rusqlite::Error> {
    // 行映射：working_dir 空 = 全局 session（workspace None），非空 = 项目级
    let map_row = |row: &rusqlite::Row| -> rusqlite::Result<SessionSummary> {
        let id: String = row.get(0)?;
        let updated_at: String = row.get(1)?;
        let working_dir: String = row.get(2)?;
        let msg_count: i64 = row.get(3)?;
        let first_user_json: Option<String> = row.get(4)?;
        let title = first_user_json
            .as_deref()
            .and_then(extract_first_text)
            .unwrap_or_else(|| "(空会话)".to_string());
        Ok(SessionSummary {
            id,
            title,
            updated_at,
            message_count: msg_count as u64,
            workspace: if working_dir.is_empty() { None } else { Some(working_dir) },
            // TODO 子 agent 落地后从 agent_sessions.parent_session_id 列读取
            parent_session_id: None,
        })
    };

    const SELECT: &str = "SELECT s.id, s.updated_at, s.working_dir,
            (SELECT COUNT(*) FROM agent_messages m WHERE m.session_id = s.id),
            (SELECT m.content FROM agent_messages m
             WHERE m.session_id = s.id AND m.role = 'user' ORDER BY m.seq LIMIT 1)
            FROM agent_sessions s";

    match workspace {
        Some(w) => {
            let sql = format!("{SELECT} WHERE s.working_dir = ?1 ORDER BY s.updated_at DESC");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([w], map_row)?;
            rows.collect()
        }
        None => {
            let sql = format!("{SELECT} ORDER BY s.updated_at DESC");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], map_row)?;
            rows.collect()
        }
    }
}

/// 从消息 content（Vec<ContentBlock> 的 JSON）提取首个 text block 的纯文本
fn extract_first_text(content_json: &str) -> Option<String> {
    let blocks: Vec<serde_json::Value> = serde_json::from_str(content_json).ok()?;
    for block in &blocks {
        if block.get("type").and_then(|t| t.as_str()) == Some("text") {
            if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                let t = text.trim().replace('\n', " ");
                if !t.is_empty() {
                    return Some(truncate_chars(&t, 80));
                }
            }
        }
    }
    None
}

/// 按 char 数截断（末尾加省略号）
fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
    t.push('…');
    t
}

/// 更新会话的 updated_at 时间戳
pub fn touch_session(conn: &Connection, id: &str, updated_at: &str) -> Result<(), rusqlite::Error> {
    conn.execute(
        "UPDATE agent_sessions SET updated_at = ?2 WHERE id = ?1",
        params![id, updated_at],
    )?;
    Ok(())
}

// ─── Messages CRUD ─────────────────────────────────────────────────

/// 替换会话的全部消息（先删后插，简单可靠）
pub fn replace_messages(
    conn: &Connection,
    session_id: &str,
    messages: &[Message],
    now: &str,
) -> Result<(), rusqlite::Error> {
    conn.execute("DELETE FROM agent_messages WHERE session_id = ?1", params![session_id])?;
    for (seq, msg) in messages.iter().enumerate() {
        let role = match msg.role {
            crate::agent::provider::Role::System => "system",
            crate::agent::provider::Role::User => "user",
            crate::agent::provider::Role::Assistant => "assistant",
        };
        let content = serde_json::to_string(&msg.content).unwrap_or_else(|_| "[]".to_string());
        conn.execute(
            "INSERT INTO agent_messages (session_id, seq, role, content, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![session_id, seq as i64, role, content, now],
        )?;
    }
    Ok(())
}

/// 加载会话的全部消息（按 seq 排序）
pub fn load_messages(
    conn: &Connection,
    session_id: &str,
) -> Result<Vec<Message>, rusqlite::Error> {
    let mut stmt = conn.prepare(
        "SELECT role, content FROM agent_messages WHERE session_id = ?1 ORDER BY seq",
    )?;
    let rows = stmt.query_map(params![session_id], |row| {
        let role_str: String = row.get(0)?;
        let content_json: String = row.get(1)?;
        let role = match role_str.as_str() {
            "system" => crate::agent::provider::Role::System,
            "assistant" => crate::agent::provider::Role::Assistant,
            _ => crate::agent::provider::Role::User,
        };
        let content: Vec<crate::agent::provider::ContentBlock> =
            serde_json::from_str(&content_json).unwrap_or_default();
        Ok(Message { role, content })
    })?;
    rows.collect()
}
