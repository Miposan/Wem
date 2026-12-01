//! 后台命令登记的领域侧 — 后台 bash 的登记（编队登记的哑进程一类）。
//!
//! 出生 insert running、落定 settle；daemon 启动恢复把残留 running 标
//! interrupted（进程随旧 daemon 已死）。智能后台单元（子 agent）不走本表
//! ——登记在 agents 表。SQL 在 wem-db 的 TaskStore，这里只定时间与容错口径：
//! 登记失败记日志不中断，查询失败交回调用方。

use wem_db::{Db, TaskStore};

/// 登记行（读出形态）
pub(crate) use wem_db::BackgroundTaskRow;

/// 出生登记：插入 running 行
pub(crate) fn insert_running(
    db: &Db,
    id: &str,
    origin_session: &str,
    origin_agent: &str,
    summary: &str,
    started_at: &str,
) {
    if let Err(e) = db.insert_running_task(id, origin_session, origin_agent, summary, started_at) {
        tracing::warn!("后台任务登记失败: {e}");
    }
}

/// 落定：状态 + 结局说明 + 时间戳
pub(crate) fn settle(db: &Db, id: &str, status: &str, outcome_summary: &str, settled_at: &str) {
    if let Err(e) = db.settle_task(id, status, outcome_summary, settled_at) {
        tracing::warn!("后台任务落定登记失败: {e}");
    }
}

/// 启动恢复：残留 running → interrupted（进程随旧 daemon 已死）。
/// 返回恢复的行数（日志用）
pub fn recover_interrupted(db: &Db) -> usize {
    match db.recover_interrupted_tasks(&crate::time::now_iso()) {
        Ok(n) => n,
        Err(e) => {
            tracing::warn!("后台任务恢复标记失败: {e}");
            0
        }
    }
}

/// 删除多条已被内存登记表淘汰的终态行。
pub(crate) fn delete_many(db: &Db, ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    if let Err(e) = db.delete_tasks(ids) {
        tracing::warn!("后台任务登记淘汰失败: {e}");
    }
}

/// 按会话查登记行（编队枚举：Session::roster 用），启动时间倒序
pub(crate) fn list_by_session(db: &Db, session_id: &str) -> Result<Vec<BackgroundTaskRow>, String> {
    db.tasks_in_session(session_id)
        .map_err(|error| format!("后台任务查询失败: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// init_memory_db 已建全部表（含 background_tasks）
    fn mem_db() -> Db {
        crate::repo::init_memory_db()
    }

    #[test]
    fn insert_settle_list_roundtrip() {
        let db = mem_db();
        insert_running(
            &db,
            "t1",
            "s1",
            "main",
            "cargo build",
            "2026-09-23T10:00:00",
        );
        insert_running(
            &db,
            "t2",
            "s1",
            "sub-1",
            "cargo test",
            "2026-09-23T10:01:00",
        );
        insert_running(
            &db,
            "t3",
            "s2",
            "main",
            "other session",
            "2026-09-23T10:02:00",
        );

        settle(&db, "t1", "done", "exit 0", "2026-09-23T10:05:00");

        let rows = list_by_session(&db, "s1").unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, "t2", "启动时间倒序");
        assert_eq!(rows[1].id, "t1");
        assert_eq!(rows[1].status, "done");
        assert_eq!(rows[1].settled_at.as_deref(), Some("2026-09-23T10:05:00"));
        assert_eq!(list_by_session(&db, "s2").unwrap().len(), 1);
    }

    #[test]
    fn recover_marks_running_interrupted() {
        let db = mem_db();
        insert_running(
            &db,
            "t1",
            "s1",
            "main",
            "cargo build",
            "2026-09-23T10:00:00",
        );
        settle(&db, "t2", "done", "exit 0", "2026-09-23T10:01:00");
        // t2 没插入过（settle 落空）——先补一条 running 再落定，凑两条记录
        insert_running(&db, "t2", "s1", "main", "cargo test", "2026-09-23T10:00:30");
        settle(&db, "t2", "done", "exit 0", "2026-09-23T10:01:00");

        let n = recover_interrupted(&db);
        assert_eq!(n, 1, "只有 running 的 t1 被恢复标记");
        let rows = list_by_session(&db, "s1").unwrap();
        let t1 = rows.iter().find(|r| r.id == "t1").unwrap();
        assert_eq!(t1.status, "interrupted");
        let t2 = rows.iter().find(|r| r.id == "t2").unwrap();
        assert_eq!(t2.status, "done", "已落定的不受恢复影响");
    }
}
