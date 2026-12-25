//! Live connections owned by this process. Dropping or shutting down a client
//! closes its transport, which kills and reaps an owned stdio child.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;

use super::client::{McpClient, McpLimits};

const SHUTDOWN_BUDGET: Duration = Duration::from_secs(3);

pub type SharedClient = Arc<Mutex<McpClient>>;

pub struct McpRegistry {
    clients: Mutex<HashMap<String, SharedClient>>,
    started_at: i64,
    limits: McpLimits,
}

impl Default for McpRegistry {
    fn default() -> Self {
        Self::new(McpLimits::default())
    }
}

impl McpRegistry {
    pub fn new(limits: McpLimits) -> Self {
        Self {
            clients: Mutex::default(),
            started_at: crate::domain::now_ms(),
            limits,
        }
    }

    /// Ledger rows last updated before this instant belong to an earlier process.
    pub fn started_at(&self) -> i64 {
        self.started_at
    }

    pub fn limits(&self) -> &McpLimits {
        &self.limits
    }

    pub async fn insert(&self, id: &str, client: McpClient) {
        let previous = self
            .clients
            .lock()
            .await
            .insert(id.to_owned(), Arc::new(Mutex::new(client)));
        if let Some(previous) = previous {
            close(previous).await;
        }
    }

    pub async fn get(&self, id: &str) -> Option<SharedClient> {
        self.clients.lock().await.get(id).cloned()
    }

    pub async fn connected_ids(&self) -> Vec<String> {
        self.clients.lock().await.keys().cloned().collect()
    }

    pub async fn remove(&self, id: &str) -> bool {
        let removed = self.clients.lock().await.remove(id);
        match removed {
            Some(client) => {
                close(client).await;
                true
            }
            None => false,
        }
    }

    pub async fn shutdown_all(&self) {
        let clients: Vec<SharedClient> =
            self.clients.lock().await.drain().map(|(_, c)| c).collect();
        let closing = futures_util::future::join_all(clients.into_iter().map(close));
        let _ = tokio::time::timeout(SHUTDOWN_BUDGET, closing).await;
    }
}

async fn close(client: SharedClient) {
    // Wait briefly for an in-flight call to release the client. If it does not,
    // dropping our reference lets the call finish and the transport's Drop then
    // kills the child.
    if let Ok(mut guard) = tokio::time::timeout(SHUTDOWN_BUDGET, client.lock()).await {
        guard.shutdown().await;
    }
}
