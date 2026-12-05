//! 持久登记 — background_tasks 表与作业输出文件的清理
//!
//! 内核只产出「出生 / 落定 / 淘汰」三件事实（BackgroundLedger）；存哪、存不存
//! 在这里：表是会话库的，输出文件的布局是会话数据目录的——两样都是业务的

use std::sync::Arc;

use wem_agent_core::agent::background::{
    BackgroundLedger, BackgroundStatus, BackgroundTask, PersistedIdentity, PersistedOutcome,
};
use wem_db::Db;

use crate::repo::background_repo::BackgroundTaskRow;

pub struct TaskLedger {
    db: Db,
    /// 作业所属作用域的关联键：输出文件按它派生目录
    scope_id: String,
}

impl TaskLedger {
    pub fn new(db: Db, scope_id: String) -> Self {
        Self { db, scope_id }
    }

    /// 冷装载恢复：持久行 → 内存终态（读写同一张表，见 PersistedOutcome）
    pub fn restored_status(row: &BackgroundTaskRow) -> BackgroundStatus {
        PersistedOutcome::from_row(&row.status, row.outcome_summary.as_deref()).to_status()
    }

    /// 管理器关闭时作业没跑起来：刚登记的 running 行自己收尾，别留一条永远
    /// running 的持久行
    pub fn settle(&self, id: &str, outcome: &PersistedOutcome) {
        crate::repo::background_repo::settle(
            &self.db,
            id,
            outcome.label(),
            &outcome.summary(),
            &crate::time::now_iso(),
        );
    }
}

impl BackgroundLedger for TaskLedger {
    fn insert_running(&self, identity: PersistedIdentity<'_>) {
        crate::repo::background_repo::insert_running(
            &self.db,
            identity.id,
            identity.scope_id,
            identity.owner,
            identity.summary,
            identity.started_at,
        );
    }

    fn settle(&self, id: &str, outcome: &PersistedOutcome) {
        TaskLedger::settle(self, id, outcome)
    }

    /// 淘汰的终态行：后台命令的输出文件一并删掉，库行按 id 批量删
    fn discard(&self, removed: &[Arc<BackgroundTask>]) {
        let mut ids = Vec::new();
        for record in removed {
            if !record.kind.is_background_command() {
                continue;
            }
            let path = crate::agent::process::output_path_for(
                &self.scope_id,
                &record.agent_id,
                &record.id,
            );
            let _ = std::fs::remove_file(path);
            ids.push(record.id.clone());
        }
        crate::repo::background_repo::delete_many(&self.db, &ids);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::sessions::notice_bus::NoticeBus;
    use wem_agent_core::agent::background::{
        BackgroundFailureReason, BackgroundKind, BackgroundRegistry,
    };

    /// 淘汰三处一起：内存登记表、库行、输出文件
    #[tokio::test]
    async fn pruning_removes_memory_db_and_output_together() {
        // 输出文件落在数据根的会话目录下：先指到临时目录，会话 id 本用例独一份
        crate::tests::init_test_data_root();
        let session = crate::tests::unique_session_id("prune");
        let registry = Arc::new(BackgroundRegistry::new(
            Arc::new(|| {}),
            Arc::new(NoticeBus::new(session.clone())),
            Arc::new(crate::agent::sessions::prompt_text::DefaultPrompt),
        ));
        let db = wem_db::init_memory_db();
        let ledger = Arc::new(TaskLedger::new(db.clone(), session.clone()));
        for i in 0..22 {
            let id = format!("t{i:02}");
            let path = crate::agent::process::output_path_for(&session, "main", &id);
            std::fs::create_dir_all(path.parent().expect("输出路径有父目录")).unwrap();
            std::fs::write(&path, "ok\n").unwrap();
            registry.register(BackgroundTask {
                id: id.clone(),
                agent_id: "main".into(),
                kind: BackgroundKind::background_command(),
                summary: id.clone(),
                status: BackgroundStatus::Done { exit: Some(0) },
                output: None,
                stop: None,
                started_at: format!("10:{i:02}"),
                updated_at: format!("10:{i:02}"),
            });
            crate::repo::background_repo::insert_running(&db, &id, &session, "main", &id, "10:00");
            crate::repo::background_repo::settle(&db, &id, "done", "exit 0", "10:01");
        }

        wem_agent_core::agent::background::prune_background_tasks(
            &registry,
            &Some(ledger.clone() as Arc<dyn BackgroundLedger>),
        )
        .await;

        assert_eq!(registry.list().len(), 20);
        assert_eq!(
            crate::repo::background_repo::list_by_session(&db, &session)
                .unwrap()
                .len(),
            20
        );
        for i in 0..2 {
            let path =
                crate::agent::process::output_path_for(&session, "main", &format!("t{i:02}"));
            assert!(!tokio::fs::try_exists(path).await.unwrap());
        }
        assert!(
            tokio::fs::try_exists(crate::agent::process::output_path_for(
                &session, "main", "t21"
            ))
            .await
            .unwrap()
        );
    }

    /// 持久状态标签写读同源：每一类终态写进库里再读回来，必须还是同一类。
    /// 这条测试盯的是「写侧一份 match、读侧一份 match」的漂移——
    /// 加一类失败却忘了改读侧时，恢复出来的会是 cancelled
    #[test]
    fn persisted_outcome_roundtrips_through_db() {
        let db = wem_db::init_memory_db();
        let cases = [
            BackgroundStatus::Done { exit: Some(0) },
            BackgroundStatus::Done { exit: Some(130) },
            BackgroundStatus::Done { exit: None },
            BackgroundStatus::Failed(BackgroundFailureReason::command(
                "spawn failed: no such file",
            )),
            BackgroundStatus::Failed(BackgroundFailureReason::sub_agent("agent crashed")),
            BackgroundStatus::Failed(BackgroundFailureReason::output_persistence("disk full")),
            BackgroundStatus::Failed(BackgroundFailureReason::daemon_interrupted("daemon 重启")),
            BackgroundStatus::Cancelled,
            BackgroundStatus::TimedOut,
        ];
        let ledger = TaskLedger::new(db.clone(), "session-1".into());
        for (index, status) in cases.iter().enumerate() {
            let id = format!("t{index}");
            crate::repo::background_repo::insert_running(
                &db,
                &id,
                "session-1",
                "main",
                "cmd",
                "2026-01-01T00:00:00",
            );
            let written = PersistedOutcome::from_status(status).expect("终态应有持久形态");
            ledger.settle(&id, &written);

            let row = crate::repo::background_repo::list_by_session(&db, "session-1")
                .expect("查询")
                .into_iter()
                .find(|row| row.id == id)
                .expect("行还在");
            assert_eq!(
                TaskLedger::restored_status(&row).label(),
                status.label(),
                "内存终态经库往返后应一致: {id}"
            );
        }
    }
}
