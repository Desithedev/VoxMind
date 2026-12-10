//! Background health watcher, atomic Cloud-to-Local switchover, and event relays.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use core_types::{SttMode, TranscriptEvent};
use tokio::sync::{mpsc, watch, Mutex as AsyncMutex, RwLock as AsyncRwLock};
use tokio::task::JoinHandle;

use crate::cloud::CloudConnectionHealth;
use crate::provider::{SttSessionConfig, TranscriptionProvider};

use super::buffer::{ForwardGuard, ReconnectBuffer, RouteTarget};
use super::{FallbackNoticeCallback, LocalSttBuilder, SttFallbackNotice};

pub(super) struct WatcherParams {
    pub(super) session_id: String,
    pub(super) cfg: Arc<Mutex<SttSessionConfig>>,
    pub(super) health_rx: watch::Receiver<CloudConnectionHealth>,
    pub(super) stop_rx: watch::Receiver<bool>,
    pub(super) route: Arc<AsyncRwLock<RouteTarget>>,
    pub(super) local_builder: LocalSttBuilder,
    pub(super) on_fallback: Option<FallbackNoticeCallback>,
    pub(super) local_active_flag: Arc<AtomicBool>,
    pub(super) reconnect_buffer: Arc<Mutex<ReconnectBuffer>>,
    pub(super) forward_guard: Arc<Mutex<ForwardGuard>>,
    pub(super) switched_tx: watch::Sender<bool>,
    pub(super) outer_tx: mpsc::Sender<TranscriptEvent>,
    pub(super) local_forward_task: Arc<AsyncMutex<Option<JoinHandle<()>>>>,
    pub(super) bg_cloud_stop_task: Arc<AsyncMutex<Option<JoinHandle<()>>>>,
}

pub(super) async fn run_health_failover_watcher(mut params: WatcherParams) {
    let mut missing_local_notice_sent = false;

    loop {
        let current_health = params.health_rx.borrow().clone();
        match current_health {
            CloudConnectionHealth::Connected => {
                missing_local_notice_sent = false;
                if let Ok(mut buf) = params.reconnect_buffer.lock() {
                    buf.clear();
                }
            }
            CloudConnectionHealth::Reconnecting { .. } => {}
            CloudConnectionHealth::DegradedExceeded {
                elapsed_ms,
                last_error,
            } => {
                if !missing_local_notice_sent {
                    let reason =
                        format!("Cloud STT disconnected for {elapsed_ms}ms ({last_error})");
                    let cfg_snapshot = params
                        .cfg
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clone();
                    let cfg_for_build = cfg_snapshot.clone();
                    let builder = Arc::clone(&params.local_builder);
                    let build_res =
                        tokio::task::spawn_blocking(move || builder(&cfg_for_build)).await;

                    match build_res {
                        Ok(Ok(mut local)) => {
                            match local.start(&params.session_id, cfg_snapshot).await {
                                Ok(local_rx) => {
                                    let replayed_ok =
                                        perform_atomic_switchover(&params, local, local_rx, reason)
                                            .await;
                                    if replayed_ok {
                                        return;
                                    }
                                }
                                Err(err) => {
                                    missing_local_notice_sent = true;
                                    emit_fallback_notice(
                                        &params.on_fallback,
                                        SttFallbackNotice {
                                            from: SttMode::CloudWs,
                                            to: SttMode::Local,
                                            local_active: false,
                                            reason: format!(
                                                "{reason}; local STT failed to start: {err}"
                                            ),
                                        },
                                    );
                                }
                            }
                        }
                        Ok(Err(err)) => {
                            missing_local_notice_sent = true;
                            emit_fallback_notice(
                                &params.on_fallback,
                                SttFallbackNotice {
                                    from: SttMode::CloudWs,
                                    to: SttMode::Local,
                                    local_active: false,
                                    reason: format!("{reason}; local STT unavailable: {err}"),
                                },
                            );
                        }
                        Err(join_err) => {
                            missing_local_notice_sent = true;
                            emit_fallback_notice(
                                &params.on_fallback,
                                SttFallbackNotice {
                                    from: SttMode::CloudWs,
                                    to: SttMode::Local,
                                    local_active: false,
                                    reason: format!(
                                        "{reason}; local STT builder task panicked: {join_err}"
                                    ),
                                },
                            );
                        }
                    }
                }
            }
        }

        tokio::select! {
            _ = params.stop_rx.changed() => {
                if *params.stop_rx.borrow() {
                    return;
                }
            }
            changed = params.health_rx.changed() => {
                if changed.is_err() {
                    return;
                }
            }
        }
    }
}

async fn perform_atomic_switchover(
    params: &WatcherParams,
    mut local: Box<dyn TranscriptionProvider>,
    local_rx: mpsc::Receiver<TranscriptEvent>,
    reason: String,
) -> bool {
    let mut route_guard = params.route.write().await;
    if !matches!(*route_guard, RouteTarget::Cloud(_)) {
        let _ = local.stop().await;
        return false;
    }

    let offset = {
        let mut fg = params
            .forward_guard
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        fg.switched_to_local = true;
        fg.next_safe_local_base
    };
    let _ = params.switched_tx.send(true);

    let local_fwd = tokio::spawn(forward_local_events(
        local_rx,
        params.outer_tx.clone(),
        offset,
    ));
    *params.local_forward_task.lock().await = Some(local_fwd);

    let buffered_chunks = match params.reconnect_buffer.lock() {
        Ok(mut buf) => buf.drain_chronological(),
        Err(_) => Vec::new(),
    };
    for chunk in buffered_chunks {
        let _ = local
            .push_audio(chunk.channel, chunk.timestamp_ms, &chunk.samples_16khz)
            .await;
    }

    let old_route = std::mem::replace(&mut *route_guard, RouteTarget::Local(local));
    params.local_active_flag.store(true, Ordering::Release);
    drop(route_guard);

    if let RouteTarget::Cloud(mut old_cloud) = old_route {
        let bg_task = tokio::spawn(async move {
            let _ = old_cloud.stop().await;
        });
        *params.bg_cloud_stop_task.lock().await = Some(bg_task);
    }

    emit_fallback_notice(
        &params.on_fallback,
        SttFallbackNotice {
            from: SttMode::CloudWs,
            to: SttMode::Local,
            local_active: true,
            reason,
        },
    );

    true
}

async fn wait_until_switched(rx: &mut watch::Receiver<bool>) {
    loop {
        if *rx.borrow_and_update() {
            return;
        }
        if rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

pub(super) async fn forward_cloud_events(
    mut cloud_rx: mpsc::Receiver<TranscriptEvent>,
    outer_tx: mpsc::Sender<TranscriptEvent>,
    forward_guard: Arc<Mutex<ForwardGuard>>,
    mut switched_rx: watch::Receiver<bool>,
) {
    loop {
        let ev = tokio::select! {
            biased;
            () = wait_until_switched(&mut switched_rx) => break,
            maybe_ev = cloud_rx.recv() => {
                match maybe_ev {
                    Some(ev) => ev,
                    None => break,
                }
            }
        };

        // Reserve channel capacity without holding `forward_guard` so a full transcript channel
        // never stalls `perform_atomic_switchover` or `push_audio`.
        let permit = tokio::select! {
            biased;
            () = wait_until_switched(&mut switched_rx) => break,
            res = outer_tx.reserve() => {
                match res {
                    Ok(permit) => permit,
                    Err(_) => break,
                }
            }
        };

        // Synchronous critical section: `permit.send` never blocks or awaits, ensuring strict
        // happens-before ordering between Cloud segment_id tracking and Local offset selection.
        let mut fg = forward_guard.lock().unwrap_or_else(PoisonError::into_inner);
        if fg.switched_to_local {
            break;
        }
        let next_base = ev.segment_id.saturating_add(1);
        if next_base > fg.next_safe_local_base {
            fg.next_safe_local_base = next_base;
        }
        permit.send(ev);
    }
}

pub(super) async fn forward_local_events(
    mut local_rx: mpsc::Receiver<TranscriptEvent>,
    outer_tx: mpsc::Sender<TranscriptEvent>,
    segment_id_offset: u64,
) {
    while let Some(mut ev) = local_rx.recv().await {
        ev.segment_id = ev.segment_id.saturating_add(segment_id_offset);
        if outer_tx.send(ev).await.is_err() {
            break;
        }
    }
}

pub(super) fn emit_fallback_notice(cb: &Option<FallbackNoticeCallback>, notice: SttFallbackNotice) {
    if let Some(callback) = cb {
        callback(notice);
    }
}
