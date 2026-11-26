//! 命令总线：按车道调度后台执行，同车道串行、跨车道并发。

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::{mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Duration;

use super::command::{CommandEnvelope, CommandResult, Lane};
use super::execute::execute;

use crate::daemon_api::DaemonApi;

const LANE_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) struct CommandBus {
    tx: mpsc::UnboundedSender<CommandEnvelope>,
    result_rx: mpsc::UnboundedReceiver<CommandResult>,
    shutdown_tx: watch::Sender<bool>,
    actor: JoinHandle<()>,
    stopped: bool,
}

struct LaneWorker {
    id: u64,
    tx: mpsc::UnboundedSender<CommandEnvelope>,
}

impl CommandBus {
    #[cfg(test)]
    pub(crate) fn spawn(client: Arc<dyn DaemonApi>) -> Self {
        Self::spawn_with_epochs(
            client,
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU64::new(0)),
        )
    }

    pub(crate) fn spawn_with_epochs(
        client: Arc<dyn DaemonApi>,
        session_generation: Arc<AtomicU64>,
        cancel_epoch: Arc<AtomicU64>,
    ) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let (result_tx, result_rx) = mpsc::unbounded_channel();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let actor = tokio::spawn(dispatch(
            client,
            rx,
            result_tx,
            shutdown_rx,
            session_generation,
            cancel_epoch,
        ));
        Self {
            tx,
            result_rx,
            shutdown_tx,
            actor,
            stopped: false,
        }
    }

    pub(crate) fn send(&self, command: CommandEnvelope) -> Result<(), ()> {
        self.tx.send(command).map_err(|_| ())
    }

    pub(crate) fn try_result(&mut self) -> Option<CommandResult> {
        self.result_rx.try_recv().ok()
    }

    /// 等一个后台结果。主循环在 select 里用它，所以这里就是普通等。
    pub(crate) async fn result(&mut self) -> Option<CommandResult> {
        self.result_rx.recv().await
    }

    /// 测试专用：等一个后台结果，等不到就报错。
    ///
    /// 同步等在这里会把「命令根本没发出去」表现成整轮测试挂死（libtest 只在用例
    /// 结束时才打印结果），所以测试用这个版本，把卡住变成一条明确的失败。
    #[cfg(test)]
    pub(crate) async fn test_result(&mut self) -> Option<CommandResult> {
        match tokio::time::timeout(std::time::Duration::from_secs(10), self.result_rx.recv()).await
        {
            Ok(result) => result,
            Err(_) => panic!("十秒内没有等到后台结果：命令很可能根本没有发出去"),
        }
    }

    pub(crate) fn shutdown(&mut self) {
        if self.stopped {
            return;
        }
        let _ = self.shutdown_tx.send(true);
        self.actor.abort();
        self.stopped = true;
    }
}

impl Drop for CommandBus {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn dispatch(
    client: Arc<dyn DaemonApi>,
    mut commands: mpsc::UnboundedReceiver<CommandEnvelope>,
    results: mpsc::UnboundedSender<CommandResult>,
    shutdown: watch::Receiver<bool>,
    session_generation: Arc<AtomicU64>,
    cancel_epoch: Arc<AtomicU64>,
) {
    let worker = WorkerContext {
        client,
        results,
        shutdown,
        session_generation,
        cancel_epoch,
    };
    let mut shutdown = worker.shutdown.clone();
    let mut lanes: HashMap<Lane, LaneWorker> = HashMap::new();
    let mut workers: JoinSet<Option<(Lane, u64)>> = JoinSet::new();
    let mut next_lane_id = 0u64;
    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() {
                    break;
                }
            }
            maybe = commands.recv() => {
                let Some(envelope) = maybe else { break };
                let lane = envelope.command.lane();
                if lane == Lane::Concurrent {
                    spawn_job(&mut workers, worker.clone(), envelope);
                    continue;
                }
                let mut sender = lanes.get(&lane).map(|worker| worker.tx.clone());
                if sender.as_ref().is_none_or(|tx| tx.is_closed()) {
                    let (tx, rx) = mpsc::unbounded_channel();
                    next_lane_id = next_lane_id.wrapping_add(1);
                    let lane_id = next_lane_id;
                    spawn_lane(
                        &mut workers,
                        worker.clone(),
                        rx,
                        lane.clone(),
                        lane_id,
                    );
                    lanes.insert(
                        lane.clone(),
                        LaneWorker {
                            id: lane_id,
                            tx: tx.clone(),
                        },
                    );
                    sender = Some(tx);
                }
                if let Some(tx) = sender
                    && tx.send(envelope).is_err()
                {
                    lanes.remove(&lane);
                }
            }
            joined = workers.join_next(), if !workers.is_empty() => {
                match joined {
                    Some(Ok(Some((lane, lane_id)))) => {
                        if lanes.get(&lane).is_some_and(|worker| worker.id == lane_id) {
                            lanes.remove(&lane);
                        }
                    }
                    Some(Ok(None)) => {}
                    Some(Err(_)) => {}
                    None => {}
                }
            }
        }
    }
    lanes.clear();
    workers.abort_all();
}

#[derive(Clone)]
struct WorkerContext {
    client: Arc<dyn DaemonApi>,
    results: mpsc::UnboundedSender<CommandResult>,
    shutdown: watch::Receiver<bool>,
    session_generation: Arc<AtomicU64>,
    cancel_epoch: Arc<AtomicU64>,
}

fn spawn_job(
    workers: &mut JoinSet<Option<(Lane, u64)>>,
    mut worker: WorkerContext,
    envelope: CommandEnvelope,
) {
    workers.spawn(async move {
        if (envelope.command.session_generation_sensitive()
            && envelope.session_generation < worker.session_generation.load(Ordering::Acquire))
            || (envelope.cancel_sensitive
                && envelope.cancel_epoch < worker.cancel_epoch.load(Ordering::Acquire))
        {
            return None;
        }
        let outcome = tokio::select! {
            changed = worker.shutdown.changed() => {
                let _ = changed;
                return None;
            }
            outcome = execute(worker.client, envelope.command) => outcome,
        };
        let _ = worker.results.send(CommandResult {
            request_id: envelope.request_id,
            session_generation: envelope.session_generation,
            key: envelope.key,
            outcome,
        });
        None
    });
}

fn spawn_lane(
    workers: &mut JoinSet<Option<(Lane, u64)>>,
    mut worker: WorkerContext,
    mut commands: mpsc::UnboundedReceiver<CommandEnvelope>,
    lane: Lane,
    lane_id: u64,
) {
    workers.spawn(async move {
        loop {
            let envelope = tokio::select! {
                changed = worker.shutdown.changed() => {
                    let _ = changed;
                    return Some((lane, lane_id));
                }
                received = tokio::time::timeout(LANE_IDLE_TIMEOUT, commands.recv()) => {
                    match received {
                        Ok(Some(envelope)) => envelope,
                        Ok(None) | Err(_) => return Some((lane, lane_id)),
                    }
                }
            };
            if (envelope.command.session_generation_sensitive()
                && envelope.session_generation < worker.session_generation.load(Ordering::Acquire))
                || (envelope.cancel_sensitive
                    && envelope.cancel_epoch < worker.cancel_epoch.load(Ordering::Acquire))
            {
                continue;
            }
            let outcome = tokio::select! {
                changed = worker.shutdown.changed() => {
                    let _ = changed;
                    return Some((lane, lane_id));
                }
                outcome = execute(worker.client.clone(), envelope.command) => outcome,
            };
            if worker
                .results
                .send(CommandResult {
                    request_id: envelope.request_id,
                    session_generation: envelope.session_generation,
                    key: envelope.key,
                    outcome,
                })
                .is_err()
            {
                return Some((lane, lane_id));
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn load_session_navigation_survives_generation_bump() {
        let mut app = crate::test_support::test_app().await;
        let session_id = app.agent.session_id.clone();
        app.request_resume_session(session_id.clone());
        let envelope = app
            .drain_backend_commands()
            .pop()
            .expect("LoadSession 已入队");

        let generation = app.session_generation_handle();
        generation.fetch_add(1, Ordering::AcqRel);
        let mut bus = CommandBus::spawn_with_epochs(
            app.agent.client.clone(),
            generation,
            app.cancel_epoch_handle(),
        );
        bus.send(envelope).expect("命令总线仍存活");
        let result = bus.test_result().await.expect("加载结果");

        assert!(matches!(
            result.outcome,
            super::super::command::CommandOutcome::SessionLoaded {
                session_id: loaded,
                result: Ok(_),
            } if loaded == session_id
        ));
    }
}
