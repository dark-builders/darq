//! Real-time event streaming via subscriber list.

use crate::types::RunEvent;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{RwLock, broadcast, mpsc};

/// Broadcasts run events to all subscribers.
pub struct EventBroadcaster {
    /// Per-run broadcast senders.
    channels: Arc<RwLock<HashMap<String, broadcast::Sender<RunEvent>>>>,
    /// Global channel for all events.
    global_tx: broadcast::Sender<RunEvent>,
    /// External subscribers (socket clients).
    subscribers: Arc<RwLock<Vec<mpsc::UnboundedSender<RunEvent>>>>,
    /// Channel capacity.
    capacity: usize,
}

impl EventBroadcaster {
    /// Create a new broadcaster with the given channel capacity.
    pub fn new(capacity: usize) -> Self {
        let (global_tx, _) = broadcast::channel(capacity);
        Self {
            channels: Arc::new(RwLock::new(HashMap::new())),
            global_tx,
            subscribers: Arc::new(RwLock::new(Vec::new())),
            capacity,
        }
    }

    /// Broadcast an event to all subscribers.
    pub async fn broadcast(&self, event: RunEvent) {
        let run_id = event.run_id().to_string();

        // Send to global broadcast channel
        let _ = self.global_tx.send(event.clone());

        // Send to per-run channel
        let channels = self.channels.read().await;
        if let Some(tx) = channels.get(&run_id) {
            let _ = tx.send(event.clone());
        }

        // Send to external subscribers (socket clients)
        let mut subscribers = self.subscribers.write().await;
        let before = subscribers.len();
        subscribers.retain(|tx| tx.send(event.clone()).is_ok());
        let dropped = before - subscribers.len();
        if dropped > 0 {
            tracing::debug!(
                dropped,
                remaining = subscribers.len(),
                "broadcaster: dropped disconnected subscribers"
            );
        }
    }

    /// Subscribe to events for a specific run.
    pub async fn subscribe_run(&self, run_id: &str) -> EventStream {
        let mut channels = self.channels.write().await;
        let tx = channels
            .entry(run_id.to_string())
            .or_insert_with(|| broadcast::channel(self.capacity).0);
        let rx = tx.subscribe();
        EventStream::Broadcast { rx }
    }

    /// Remove the per-run channel for a completed run.
    /// Prevents unbounded growth of the channels HashMap in long-running daemons.
    pub async fn remove_run(&self, run_id: &str) {
        let mut channels = self.channels.write().await;
        if channels.remove(run_id).is_some() {
            tracing::debug!(run_id = %run_id, "broadcaster: removed per-run channel");
        }
    }

    /// Subscribe to all events via broadcast channel.
    pub fn subscribe_all(&self) -> EventStream {
        let rx = self.global_tx.subscribe();
        EventStream::Broadcast { rx }
    }

    /// Subscribe to all events via mpsc channel (for socket clients).
    /// Returns the receiver. Events are sent to this channel in addition
    /// to the broadcast channel.
    pub async fn subscribe_external(&self) -> mpsc::UnboundedReceiver<RunEvent> {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut subscribers = self.subscribers.write().await;
        subscribers.push(tx);
        rx
    }

    /// Serialize an event to NDJSON.
    pub fn to_ndjson(event: &RunEvent) -> Result<String, serde_json::Error> {
        let mut json = serde_json::to_string(event)?;
        json.push('\n');
        Ok(json)
    }
}

/// A subscription to run events.
pub enum EventStream {
    /// Events for a specific run (broadcast).
    Broadcast { rx: broadcast::Receiver<RunEvent> },
}

impl EventStream {
    /// Receive the next event. Returns None if the channel is closed.
    pub async fn recv(&mut self) -> Option<RunEvent> {
        match self {
            EventStream::Broadcast { rx } => match rx.recv().await {
                Ok(event) => Some(event),
                Err(broadcast::error::RecvError::Lagged(_)) => rx.recv().await.ok(),
                Err(broadcast::error::RecvError::Closed) => None,
            },
        }
    }
}

impl Clone for EventBroadcaster {
    fn clone(&self) -> Self {
        Self {
            channels: Arc::clone(&self.channels),
            global_tx: self.global_tx.clone(),
            subscribers: Arc::clone(&self.subscribers),
            capacity: self.capacity,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::RunEvent;

    #[tokio::test]
    async fn test_external_subscriber_receives_events() {
        let broadcaster = EventBroadcaster::new(64);
        let mut rx = broadcaster.subscribe_external().await;

        broadcaster
            .broadcast(RunEvent::sat_started("sat-1".into(), "parent-1".into()))
            .await;

        let event = tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv())
            .await
            .expect("timeout")
            .expect("closed");

        match event {
            RunEvent::SatStarted { run_id, .. } => {
                assert_eq!(run_id, "sat-1");
            }
            _ => panic!("expected SatStarted"),
        }
    }

    #[tokio::test]
    async fn test_external_subscriber_receives_multiple_events() {
        let broadcaster = EventBroadcaster::new(64);
        let mut rx = broadcaster.subscribe_external().await;

        broadcaster
            .broadcast(RunEvent::sat_started("s1".into(), "p1".into()))
            .await;
        broadcaster
            .broadcast(RunEvent::sat_started("s2".into(), "p2".into()))
            .await;
        broadcaster
            .broadcast(RunEvent::sat_started("s3".into(), "p3".into()))
            .await;
        broadcaster
            .broadcast(RunEvent::sat_started("s4".into(), "p4".into()))
            .await;

        let mut count = 0;
        while let Ok(Some(_)) =
            tokio::time::timeout(std::time::Duration::from_millis(50), rx.recv()).await
        {
            count += 1;
        }
        assert_eq!(count, 4, "should receive all 4 events");
    }

    #[tokio::test]
    async fn test_remove_run_cleans_up_channel() {
        let broadcaster = EventBroadcaster::new(64);
        // Subscribe to two runs
        let _stream1 = broadcaster.subscribe_run("run-1").await;
        let _stream2 = broadcaster.subscribe_run("run-2").await;
        assert_eq!(broadcaster.channels.read().await.len(), 2);

        // Remove one
        broadcaster.remove_run("run-1").await;
        assert_eq!(broadcaster.channels.read().await.len(), 1);
        assert!(!broadcaster.channels.read().await.contains_key("run-1"));
        assert!(broadcaster.channels.read().await.contains_key("run-2"));

        // Removing non-existent is a no-op
        broadcaster.remove_run("run-999").await;
        assert_eq!(broadcaster.channels.read().await.len(), 1);
    }
}
