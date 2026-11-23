//! PluginHost — 会话内插件实例的存活状态。
//!
//! 插件的领域状态和存储由插件自己管理；这里只保存宿主可见的存活状态。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use wem_protocol::session::{
    PluginEvent, PluginId, PluginInvokeOutcome, PluginManifest, PluginState,
};

/// 插件只能通过这个环境接触会话运行资源，不直接持有 daemon 内部对象。
#[derive(Clone)]
pub struct PluginEnv {
    pub session_id: String,
    pub agent_id: String,
    pub working_dir: PathBuf,
    pub cancel: CancellationToken,
    pub events: broadcast::Sender<PluginEvent>,
}

/// 插件与宿主的语义命令。传输层可以为 in-process、stdio 或 WS。
pub enum PluginCommand {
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
pub trait ToolPlugin: Send + Sync {
    fn manifest(&self) -> PluginManifest;
    async fn start(&self, env: PluginEnv) -> Result<(), String>;
    async fn command(&self, command: PluginCommand) -> Result<PluginInvokeOutcome, String>;
    async fn stop(&self) -> Result<(), String>;
}

#[derive(Default)]
pub struct PluginHost {
    states: Mutex<HashMap<String, PluginState>>,
    instances: Mutex<HashMap<String, Arc<dyn ToolPlugin>>>,
}

impl PluginHost {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn state(&self, plugin_id: &PluginId) -> PluginState {
        self.states
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(plugin_id.as_str())
            .copied()
            .unwrap_or(PluginState::Stopped)
    }

    /// 首次 operation 调用时启动 PluginInstance。
    pub fn ensure_running(&self, plugin_id: &PluginId) {
        self.states
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(plugin_id.as_str().to_string())
            .or_insert(PluginState::Running);
    }

    pub fn fail(&self, plugin_id: &PluginId) {
        self.states
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(plugin_id.as_str().to_string(), PluginState::Failed);
    }

    pub fn stop(&self, plugin_id: &PluginId) {
        self.states
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(plugin_id.as_str().to_string(), PluginState::Stopped);
    }

    pub fn install(&self, plugin: Arc<dyn ToolPlugin>) {
        let id = plugin.manifest().id.to_string();
        self.instances
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, plugin);
    }

    pub fn get(&self, plugin_id: &PluginId) -> Option<Arc<dyn ToolPlugin>> {
        self.instances
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(plugin_id.as_str())
            .cloned()
    }

    pub fn manifests(&self) -> Vec<PluginManifest> {
        self.instances
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|plugin| plugin.manifest())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_instances_are_lazy_and_fail_closed() {
        let host = PluginHost::new();
        let shell = PluginId::builtin("shell");
        assert_eq!(host.state(&shell), PluginState::Stopped);
        host.ensure_running(&shell);
        assert_eq!(host.state(&shell), PluginState::Running);
        host.fail(&shell);
        assert_eq!(host.state(&shell), PluginState::Failed);
    }
}
