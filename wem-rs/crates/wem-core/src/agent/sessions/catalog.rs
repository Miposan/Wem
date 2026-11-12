//! SessionCatalog — 活跃 Session 的内存目录。
//!
//! 只负责读写集合与原子移除；装载、命令路由和维护策略不在这里。

use std::sync::Arc;

use dashmap::DashMap;

use super::Session;

#[derive(Clone, Default)]
pub struct SessionCatalog {
    sessions: Arc<DashMap<String, Arc<Session>>>,
}

impl SessionCatalog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn shared_map(&self) -> Arc<DashMap<String, Arc<Session>>> {
        self.sessions.clone()
    }

    pub fn insert(&self, id: String, session: Arc<Session>) {
        self.sessions.insert(id, session);
    }

    pub fn get(&self, id: &str) -> Option<Arc<Session>> {
        self.sessions.get(id).map(|entry| entry.value().clone())
    }

    pub fn remove_if<F>(&self, id: &str, predicate: F) -> Option<(String, Arc<Session>)>
    where
        F: FnOnce(&String, &Arc<Session>) -> bool,
    {
        self.sessions.remove_if(id, predicate)
    }

    pub fn list(&self) -> Vec<Arc<Session>> {
        self.sessions
            .iter()
            .map(|entry| entry.value().clone())
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }
}
