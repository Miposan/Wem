//! AppHost — Session 内的工具 App 实例状态。
//!
//! App 的领域状态和存储由 App 自己管理；这里只保存宿主可见的存活状态。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use wem_protocol::session::{AppEvent, AppId, AppInvokeOutcome, AppManifest, AppState};

/// App 只能通过这个环境接触会话运行资源，不直接持有 daemon 内部对象。
#[derive(Clone)]
pub struct AppEnv {
    pub session_id: String,
    pub agent_id: String,
    pub working_dir: PathBuf,
    pub cancel: CancellationToken,
    pub events: broadcast::Sender<AppEvent>,
}

/// App 与宿主的语义命令。传输层可以为 in-process、stdio 或 WS。
pub enum AppCommand {
    Invoke {
        operation: String,
        input: serde_json::Value,
    },
    Cancel {
        invocation_id: String,
    },
    Shutdown,
}

#[async_trait::async_trait]
pub trait ToolApp: Send + Sync {
    fn manifest(&self) -> AppManifest;
    async fn start(&self, env: AppEnv) -> Result<(), String>;
    async fn command(&self, command: AppCommand) -> Result<AppInvokeOutcome, String>;
    async fn stop(&self) -> Result<(), String>;
}

#[derive(Default)]
pub struct AppHost {
    states: Mutex<HashMap<String, AppState>>,
    instances: Mutex<HashMap<String, Arc<dyn ToolApp>>>,
}

impl AppHost {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn state(&self, app_id: &AppId) -> AppState {
        self.states
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(app_id.as_str())
            .copied()
            .unwrap_or(AppState::Stopped)
    }

    /// 首次 operation 调用时启动 AppInstance。
    pub fn ensure_running(&self, app_id: &AppId) {
        self.states
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(app_id.as_str().to_string())
            .or_insert(AppState::Running);
    }

    pub fn fail(&self, app_id: &AppId) {
        self.states
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(app_id.as_str().to_string(), AppState::Failed);
    }

    pub fn stop(&self, app_id: &AppId) {
        self.states
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(app_id.as_str().to_string(), AppState::Stopped);
    }

    pub fn install(&self, app: Arc<dyn ToolApp>) {
        let id = app.manifest().id.to_string();
        self.instances
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, app);
    }

    pub fn get(&self, app_id: &AppId) -> Option<Arc<dyn ToolApp>> {
        self.instances
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(app_id.as_str())
            .cloned()
    }

    pub fn manifests(&self) -> Vec<AppManifest> {
        self.instances
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|app| app.manifest())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_instances_are_lazy_and_fail_closed() {
        let host = AppHost::new();
        let shell = AppId::builtin("shell");
        assert_eq!(host.state(&shell), AppState::Stopped);
        host.ensure_running(&shell);
        assert_eq!(host.state(&shell), AppState::Running);
        host.fail(&shell);
        assert_eq!(host.state(&shell), AppState::Failed);
    }
}
