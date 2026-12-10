//! Shared dual-channel WebSocket connection health state and degradation monitor.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use core_types::SpeakerChannel;
use tokio::sync::{watch, Notify};

use crate::cloud::config::CloudConnectionHealth;

pub(super) struct SharedHealthState {
    you_connected: bool,
    them_connected: bool,
    you_disconnected_since: Option<Instant>,
    them_disconnected_since: Option<Instant>,
    last_error: Option<String>,
    pub(super) stopped: bool,
}

impl SharedHealthState {
    pub(super) fn new() -> Self {
        Self {
            you_connected: false,
            them_connected: false,
            you_disconnected_since: None,
            them_disconnected_since: None,
            last_error: None,
            stopped: false,
        }
    }

    pub(super) fn set_connected(&mut self, channel: SpeakerChannel) {
        match channel {
            SpeakerChannel::You => {
                self.you_connected = true;
                self.you_disconnected_since = None;
            }
            SpeakerChannel::Them => {
                self.them_connected = true;
                self.them_disconnected_since = None;
            }
        }
        if self.you_connected && self.them_connected {
            self.last_error = None;
        }
    }

    pub(super) fn set_disconnected(&mut self, channel: SpeakerChannel, err: String) {
        let now = Instant::now();
        match channel {
            SpeakerChannel::You => {
                self.you_connected = false;
                self.you_disconnected_since.get_or_insert(now);
            }
            SpeakerChannel::Them => {
                self.them_connected = false;
                self.them_disconnected_since.get_or_insert(now);
            }
        }
        self.last_error = Some(err);
    }

    pub(super) fn evaluate(
        &self,
        threshold: Duration,
    ) -> (CloudConnectionHealth, Option<Instant>, bool) {
        if self.you_connected && self.them_connected {
            return (CloudConnectionHealth::Connected, None, self.stopped);
        }
        let earliest = match (self.you_disconnected_since, self.them_disconnected_since) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let last_error = self
            .last_error
            .clone()
            .unwrap_or_else(|| "cloud WebSocket disconnected".to_owned());

        let Some(since) = earliest else {
            return (
                CloudConnectionHealth::Reconnecting { last_error },
                None,
                self.stopped,
            );
        };

        let elapsed = Instant::now().saturating_duration_since(since);
        if elapsed >= threshold {
            let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
            (
                CloudConnectionHealth::DegradedExceeded {
                    elapsed_ms,
                    last_error,
                },
                None,
                self.stopped,
            )
        } else {
            let deadline = since.checked_add(threshold);
            (
                CloudConnectionHealth::Reconnecting { last_error },
                deadline,
                self.stopped,
            )
        }
    }
}

pub(super) fn mark_channel_disconnected(
    health_state: &Arc<Mutex<SharedHealthState>>,
    health_notify: &Arc<Notify>,
    channel: SpeakerChannel,
    reason: String,
) {
    if let Ok(mut guard) = health_state.lock() {
        guard.set_disconnected(channel, reason);
    }
    health_notify.notify_one();
}

pub(super) async fn run_health_monitor(
    threshold: Duration,
    health_state: Arc<Mutex<SharedHealthState>>,
    health_notify: Arc<Notify>,
    health_tx: watch::Sender<CloudConnectionHealth>,
) {
    loop {
        let (next_health, deadline_opt, stopped) = {
            let Ok(guard) = health_state.lock() else {
                return;
            };
            guard.evaluate(threshold)
        };

        let _ = health_tx.send_if_modified(|cur| {
            if *cur == next_health {
                false
            } else {
                *cur = next_health.clone();
                true
            }
        });

        if stopped {
            return;
        }

        if let Some(deadline) = deadline_opt {
            tokio::select! {
                () = health_notify.notified() => {}
                () = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {}
            }
        } else {
            health_notify.notified().await;
        }
    }
}
