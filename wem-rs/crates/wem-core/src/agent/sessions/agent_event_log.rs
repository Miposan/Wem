//! AgentEventLog — 一个 agent 的事实事件日志
//!
//! 一份日志 = session_events 表里键相同的全部行，键：主会话是会话 id、
//! 子 agent 是它自己的 id。日志里记消息、输入、压缩、清空和任务边界这类需要恢复的事实。
//! 写入只经 append 一条路。
//!
//! 从表实例化（重放）与持久化（追加）都归这个对象；SQL 细节在
//! repo/session_repo（数据库方言层），这里只表达「一份日志」的行为。

use wem_protocol::message::Message;
use wem_protocol::session::AgentConfig;

use super::events::SessionEvent;
use crate::repo::Db;

/// 一个 agent 的持久化事件日志。无 DB（测试态）时写入丢弃、读取返回空。
/// Clone 便宜（键字符串 + 可克隆的 db 句柄）——输出源闭包按调用克隆
#[derive(Clone)]
pub struct AgentEventLog {
    key: String,
    db: Option<Db>,
}

impl AgentEventLog {
    pub fn new(key: String, db: Option<Db>) -> Self {
        Self { key, db }
    }

    /// 日志键（主会话 = 会话 id；子 agent = agent id）
    pub fn key(&self) -> &str {
        &self.key
    }

    /// 追加一条事件（唯一写入路径；失败告警不中断——尽力持久）
    pub fn append(&self, actor: &str, event: &SessionEvent) {
        let Some(db) = self.db.as_ref() else { return };
        let conn = crate::repo::init::lock_db(db);
        let now = crate::util::now_iso();
        if let Err(e) =
            crate::repo::session_repo::append(&conn, &self.key, Some(actor), event, &now)
        {
            tracing::warn!("事件写入日志失败（{}）: {e}", self.key);
        }
    }

    /// 从表实例化（重放之一）：派生上下文——消息视图 + 来源标注。
    /// 恢复会话、唤醒子 agent 都用它重建内存上下文；坏日志按空上下文走
    pub fn derive_messages(&self) -> Vec<Message> {
        let Some(db) = self.db.as_ref() else {
            return Vec::new();
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::derive_messages(&conn, &self.key).unwrap_or_default()
    }

    /// 截至某序号（含）的派生视图——rewind 边界校验用（先算回退后的模型
    /// 视角，检查工具配对是否完整再落账）
    pub fn derive_messages_up_to(&self, up_to_seq: i64) -> Vec<Message> {
        let Some(db) = self.db.as_ref() else {
            return Vec::new();
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::derive_messages_up_to(&conn, &self.key, up_to_seq)
            .unwrap_or_default()
    }

    /// 流里最大的事件序号（rewind 边界校验：回退点必须落在已有事件之前）
    pub fn max_seq(&self) -> Option<i64> {
        let db = self.db.as_ref()?;
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::max_seq(&conn, &self.key)
    }

    /// 回退目标是否仍在当前展示视图里（防止复活已被回退遮蔽的路径）
    pub fn rewind_target_visible(&self, target_seq: i64) -> bool {
        let Some(db) = self.db.as_ref() else {
            return false;
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::rewind_target_visible(&conn, &self.key, target_seq)
    }

    /// 当前有效历史里的安全回退点（展示与执行共用的内部读模型）
    pub fn rewind_candidates(&self) -> Vec<crate::repo::session_repo::RewindCandidate> {
        let Some(db) = self.db.as_ref() else {
            return Vec::new();
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::rewind_candidates(&conn, &self.key)
    }

    /// 按 opaque id 找当前仍可用的回退点
    pub fn rewind_candidate(
        &self,
        point_id: &str,
    ) -> Option<crate::repo::session_repo::RewindCandidate> {
        self.rewind_candidates()
            .into_iter()
            .find(|candidate| candidate.point.id == point_id)
    }

    /// 从表实例化（重放之二）：最后一条 Meta——配置的持久真相。
    /// 出生写第一条、改配置追加，恢复 / 唤醒 / 物化都取最后一个
    pub fn last_meta(&self) -> Option<(Option<String>, AgentConfig)> {
        let db = self.db.as_ref()?;
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::last_meta(&conn, &self.key)
    }

    /// 未消费的排队输入（崩溃恢复重投用；见 session_repo 同名函数）
    pub fn pending_queued_inputs(&self) -> Vec<(String, Message)> {
        let Some(db) = self.db.as_ref() else {
            return Vec::new();
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::pending_queued_inputs(&conn, &self.key)
    }

    /// 尾部 n 条事件（存档查看用）
    pub fn tail(&self, n: usize) -> Vec<SessionEvent> {
        let Some(db) = self.db.as_ref() else {
            return Vec::new();
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::tail_events(&conn, &self.key, n)
    }

    /// 展示：分页读消息（只取 Message 事件，按 seq 升序，原始历史不做折叠）
    pub fn messages(&self, offset: usize, limit: usize) -> Vec<Message> {
        let Some(db) = self.db.as_ref() else {
            return Vec::new();
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::messages(&conn, &self.key, offset as i64, limit as i64)
    }

    /// 检索：关键词模糊匹配消息文本（按 seq 升序，最多 limit 条）
    pub fn search(&self, query: &str, limit: usize) -> Vec<Message> {
        let Some(db) = self.db.as_ref() else {
            return Vec::new();
        };
        let conn = crate::repo::init::lock_db(db);
        crate::repo::session_repo::search_messages(&conn, &self.key, query, limit as i64)
    }

    /// 删除整份日志（销毁会话 / 释放子 agent 时；键没了就是无主数据）
    pub fn delete(&self) {
        let Some(db) = self.db.as_ref() else { return };
        let conn = crate::repo::init::lock_db(db);
        let _ = crate::repo::session_repo::delete_session(&conn, &self.key);
    }

    /// 建索引行（仅主会话日志用：首条用户消息时物化，会话列表从此可见。
    /// 配置与 workspace 从日志里最后一条 Meta 读）。幂等由调用方的
    /// exists 检查保证
    pub fn materialize(&self) -> Result<(), String> {
        let Some(db) = self.db.as_ref() else {
            return Ok(());
        };
        let conn = crate::repo::init::lock_db(db);
        if !crate::repo::session_repo::exists(&conn, &self.key).unwrap_or(false) {
            crate::repo::session_repo::materialize(&conn, &self.key, &crate::util::now_iso())
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}
