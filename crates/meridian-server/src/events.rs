//! In-process `SSE` event broadcast bus and Outbox worker wakeup notifier.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::Serialize;
use serde_json::Value;
use tokio::sync::{Notify, broadcast};
use uuid::Uuid;

const EVENT_CHANNEL_CAPACITY: usize = 256;

/// Live server-sent event broadcast to connected `/api/v1/events` subscribers.
#[derive(Debug, Clone, Serialize)]
pub struct ServerEvent {
    pub id: String,
    pub event: String,
    pub data: Value,
    #[serde(skip)]
    pub admin_only: bool,
    #[serde(skip)]
    pub target_user_id: Option<Uuid>,
    /// Delivered to `target_user_id` alone, admins included.
    #[serde(skip)]
    pub private: bool,
}

/// Broadcast bus + worker wakeup trigger shared across route handlers and background workers.
#[derive(Clone)]
pub struct EventBus {
    tx: broadcast::Sender<ServerEvent>,
    outbox_notify: Arc<Notify>,
    seq: Arc<AtomicU64>,
    outbox_cancels: Arc<Mutex<HashMap<Uuid, Arc<AtomicBool>>>>,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl EventBus {
    /// Creates an `EventBus` with bounded broadcast channel capacity.
    #[must_use]
    pub fn new() -> Self {
        let (tx, _rx) = broadcast::channel(EVENT_CHANNEL_CAPACITY);
        Self {
            tx,
            outbox_notify: Arc::new(Notify::new()),
            seq: Arc::new(AtomicU64::new(1)),
            outbox_cancels: Arc::default(),
        }
    }

    /// Subscribes to live server events.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<ServerEvent> {
        self.tx.subscribe()
    }

    /// Wakes the background Outbox worker immediately when new work is queued or retried.
    pub fn notify_outbox(&self) {
        self.outbox_notify.notify_one();
    }

    /// Returns the shared [`Notify`] handle awaited by the background Outbox loop.
    #[must_use]
    pub fn outbox_notifier(&self) -> Arc<Notify> {
        Arc::clone(&self.outbox_notify)
    }

    /// Registers the flag read at item boundaries by the active job.
    pub fn register_outbox_cancel(&self, id: Uuid, initial: bool) -> Arc<AtomicBool> {
        let flag = Arc::new(AtomicBool::new(initial));
        self.outbox_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, Arc::clone(&flag));
        flag
    }

    /// Wakes the running job's cooperative stop check after the request is persisted.
    pub fn signal_outbox_cancel(&self, id: Uuid) {
        if let Some(flag) = self
            .outbox_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&id)
        {
            flag.store(true, Ordering::Relaxed);
        }
    }

    /// Asks every running job to stop at its next safe boundary.
    pub fn signal_all_outbox_cancels(&self) {
        for flag in self
            .outbox_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
        {
            flag.store(true, Ordering::Relaxed);
        }
    }

    /// Whether any job is still running in this process.
    #[must_use]
    pub fn has_running_outbox_jobs(&self) -> bool {
        !self
            .outbox_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    }

    pub fn clear_outbox_cancel(&self, id: Uuid) {
        self.outbox_cancels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&id);
    }

    /// Broadcasts an admin-scoped operational event (e.g. `outbox.job.updated`, `user.updated`).
    pub fn publish_admin(&self, event: &str, data: Value) {
        let id = self.next_id();
        let _ = self.tx.send(ServerEvent {
            id,
            event: event.to_owned(),
            data,
            admin_only: true,
            target_user_id: None,
            private: false,
        });
    }

    /// Broadcasts a user-scoped event (visible to `target_user_id` and admins).
    pub fn publish_user(&self, event: &str, target_user_id: Uuid, data: Value) {
        let id = self.next_id();
        let _ = self.tx.send(ServerEvent {
            id,
            event: event.to_owned(),
            data,
            admin_only: false,
            target_user_id: Some(target_user_id),
            private: false,
        });
    }

    /// Broadcasts an event only `target_user_id` receives (not other admins).
    pub fn publish_private(&self, event: &str, target_user_id: Uuid, data: Value) {
        let id = self.next_id();
        let _ = self.tx.send(ServerEvent {
            id,
            event: event.to_owned(),
            data,
            admin_only: false,
            target_user_id: Some(target_user_id),
            private: true,
        });
    }

    /// Broadcasts a public change signal to all authenticated event subscribers.
    pub fn publish_all(&self, event: &str, data: Value) {
        let _ = self.tx.send(ServerEvent {
            id: self.next_id(),
            event: event.to_owned(),
            data,
            admin_only: false,
            target_user_id: None,
            private: false,
        });
    }

    fn next_id(&self) -> String {
        self.seq.fetch_add(1, Ordering::Relaxed).to_string()
    }
}
