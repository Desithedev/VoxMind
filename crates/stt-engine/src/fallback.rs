//! Seamless Cloud-to-Local STT failover orchestrator with bounded outage audio replay
//! and monotonic `segment_id` remapping.

use std::collections::VecDeque;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use core_types::{LanguageMode, SpeakerChannel, SttMode, TranscriptEvent};
use tokio::sync::{mpsc, watch, Mutex as AsyncMutex, RwLock as AsyncRwLock};
use tokio::task::JoinHandle;

use crate::cloud::{CloudConnectionHealth, CloudWsSttProvider};
use crate::error::SttError;
use crate::provider::{SttSessionConfig, TranscriptionProvider};

const SAMPLE_RATE_HZ: usize = 16_000;
const TRANSCRIPT_CHANNEL_CAPACITY: usize = 256;

/// Factory closure used by [`AutoFallbackSttProvider`] to lazily construct a local
/// [`TranscriptionProvider`] inside `tokio::task::spawn_blocking` upon Cloud failover.
pub type LocalSttBuilder = Arc<
    dyn Fn(&SttSessionConfig) -> Result<Box<dyn TranscriptionProvider>, SttError> + Send + Sync,
>;

/// Callback invoked when [`AutoFallbackSttProvider`] fails over from Cloud STT to Local STT
/// (or reports that Local fallback models are unavailable).
pub type FallbackNoticeCallback = Arc<dyn Fn(SttFallbackNotice) + Send + Sync>;

/// Notification payload emitted when [`AutoFallbackSttProvider`] triggers fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SttFallbackNotice {
    /// Original STT mode before failover.
    pub from: SttMode,
    /// Target STT mode after failover.
    pub to: SttMode,
    /// `true` when Local STT initialized and took over transcription; `false` if Local models
    /// were missing/invalid and Cloud reconnect continues.
    pub local_active: bool,
    /// Human-readable diagnostic summary of the failover event.
    pub reason: String,
}

#[derive(Debug, Clone)]
struct BufferedAudioChunk {
    channel: SpeakerChannel,
    timestamp_ms: u64,
    samples_16khz: Vec<f32>,
}

struct ReconnectBuffer {
    you: VecDeque<BufferedAudioChunk>,
    you_samples: usize,
    them: VecDeque<BufferedAudioChunk>,
    them_samples: usize,
    max_samples_per_channel: usize,
}

impl ReconnectBuffer {
    fn new(threshold: Duration) -> Self {
        let secs = threshold.as_secs_f64();
        let computed = if secs.is_finite() && secs > 0.0 {
            (secs * SAMPLE_RATE_HZ as f64).ceil() as usize
        } else {
            SAMPLE_RATE_HZ
        };
        let max_samples_per_channel = computed.max(SAMPLE_RATE_HZ);
        Self {
            you: VecDeque::new(),
            you_samples: 0,
            them: VecDeque::new(),
            them_samples: 0,
            max_samples_per_channel,
        }
    }

    fn push(&mut self, channel: SpeakerChannel, timestamp_ms: u64, samples_16khz: &[f32]) {
        if samples_16khz.is_empty() {
            return;
        }
        let max_cap = self.max_samples_per_channel;
        let (queue, count) = match channel {
            SpeakerChannel::You => (&mut self.you, &mut self.you_samples),
            SpeakerChannel::Them => (&mut self.them, &mut self.them_samples),
        };

        let slice = if samples_16khz.len() > max_cap {
            &samples_16khz[samples_16khz.len() - max_cap..]
        } else {
            samples_16khz
        };

        while count.saturating_add(slice.len()) > max_cap {
            let Some(evicted) = queue.pop_front() else {
                *count = 0;
                break;
            };
            *count = count.saturating_sub(evicted.samples_16khz.len());
        }

        *count = count.saturating_add(slice.len());
        queue.push_back(BufferedAudioChunk {
            channel,
            timestamp_ms,
            samples_16khz: slice.to_vec(),
        });
    }

    fn clear(&mut self) {
        self.you.clear();
        self.you_samples = 0;
        self.them.clear();
        self.them_samples = 0;
    }

    fn drain_chronological(&mut self) -> Vec<BufferedAudioChunk> {
        let mut combined = Vec::with_capacity(self.you.len().saturating_add(self.them.len()));
        combined.extend(self.you.drain(..));
        combined.extend(self.them.drain(..));
        self.you_samples = 0;
        self.them_samples = 0;
        combined.sort_by_key(|chunk| chunk.timestamp_ms);
        combined
    }
}

struct ForwardGuard {
    switched_to_local: bool,
    next_safe_local_base: u64,
}

impl ForwardGuard {
    fn new() -> Self {
        Self {
            switched_to_local: false,
            next_safe_local_base: 0,
        }
    }
}

enum RouteTarget {
    Stopped,
    Cloud(Box<CloudWsSttProvider>),
    Local(Box<dyn TranscriptionProvider>),
}

struct ActiveRuntime {
    cfg: SttSessionConfig,
    route: Arc<AsyncRwLock<RouteTarget>>,
    local_active_flag: Arc<AtomicBool>,
    stop_tx: watch::Sender<bool>,
    watcher_task: Option<JoinHandle<()>>,
    cloud_forward_task: Option<JoinHandle<()>>,
    local_forward_task: Arc<AsyncMutex<Option<JoinHandle<()>>>>,
    bg_cloud_stop_task: Arc<AsyncMutex<Option<JoinHandle<()>>>>,
    reconnect_buffer: Arc<Mutex<ReconnectBuffer>>,
    health_rx: watch::Receiver<CloudConnectionHealth>,
    outer_tx: mpsc::Sender<TranscriptEvent>,
}

/// [`TranscriptionProvider`] wrapping [`CloudWsSttProvider`] with automatic 5-second outage
/// failover to a lazily instantiated local [`TranscriptionProvider`].
///
/// While Cloud WS is reconnecting, up to `fallback_disconnect_threshold` of 16 kHz audio per
/// channel is buffered in a bounded [`VecDeque`] and replayed into Local STT on switchover,
/// with Local `segment_id`s remapped strictly above the highest Cloud `segment_id`.
pub struct AutoFallbackSttProvider {
    initial_cloud: Option<CloudWsSttProvider>,
    local_builder: LocalSttBuilder,
    on_fallback: Option<FallbackNoticeCallback>,
    runtime: Option<ActiveRuntime>,
}

impl fmt::Debug for AutoFallbackSttProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AutoFallbackSttProvider")
            .field("local_active", &self.is_local_active())
            .finish_non_exhaustive()
    }
}

impl AutoFallbackSttProvider {
    /// Creates an [`AutoFallbackSttProvider`] wrapping `cloud` with a lazy `local_builder`
    /// and optional fallback notification callback.
    #[must_use]
    pub fn new(
        cloud: CloudWsSttProvider,
        local_builder: LocalSttBuilder,
        on_fallback: Option<FallbackNoticeCallback>,
    ) -> Self {
        Self {
            initial_cloud: Some(cloud),
            local_builder,
            on_fallback,
            runtime: None,
        }
    }

    /// Returns `true` if transcription has failed over to the local STT provider.
    #[must_use]
    pub fn is_local_active(&self) -> bool {
        self.runtime
            .as_ref()
            .is_some_and(|rt| rt.local_active_flag.load(Ordering::Acquire))
    }
}

#[async_trait]
impl TranscriptionProvider for AutoFallbackSttProvider {
    async fn start(
        &mut self,
        session_id: &str,
        cfg: SttSessionConfig,
    ) -> Result<mpsc::Receiver<TranscriptEvent>, SttError> {
        if self.runtime.is_some() {
            let _ = self.stop().await;
        }

        let mut cloud = self.initial_cloud.take().ok_or_else(|| {
            SttError::CloudConnectionFailed("cloud STT provider already consumed".to_owned())
        })?;

        let threshold = cloud.config().fallback_disconnect_threshold;
        let health_rx = cloud.health_receiver();
        let (outer_tx, outer_rx) = mpsc::channel(TRANSCRIPT_CHANNEL_CAPACITY);
        let forward_guard = Arc::new(Mutex::new(ForwardGuard::new()));
        let (switched_tx, switched_rx) = watch::channel(false);
        let local_active_flag = Arc::new(AtomicBool::new(false));
        let reconnect_buffer = Arc::new(Mutex::new(ReconnectBuffer::new(threshold)));
        let (stop_tx, stop_rx) = watch::channel(false);
        let local_forward_task = Arc::new(AsyncMutex::new(None));
        let bg_cloud_stop_task = Arc::new(AsyncMutex::new(None));

        match cloud.start(session_id, cfg.clone()).await {
            Ok(cloud_rx) => {
                let route = Arc::new(AsyncRwLock::new(RouteTarget::Cloud(Box::new(cloud))));
                let cloud_forward_task = tokio::spawn(forward_cloud_events(
                    cloud_rx,
                    outer_tx.clone(),
                    Arc::clone(&forward_guard),
                    switched_rx,
                ));

                let watcher_task = tokio::spawn(run_health_failover_watcher(WatcherParams {
                    session_id: session_id.to_owned(),
                    cfg: cfg.clone(),
                    health_rx: health_rx.clone(),
                    stop_rx,
                    route: Arc::clone(&route),
                    local_builder: Arc::clone(&self.local_builder),
                    on_fallback: self.on_fallback.clone(),
                    local_active_flag: Arc::clone(&local_active_flag),
                    reconnect_buffer: Arc::clone(&reconnect_buffer),
                    forward_guard,
                    switched_tx,
                    outer_tx: outer_tx.clone(),
                    local_forward_task: Arc::clone(&local_forward_task),
                    bg_cloud_stop_task: Arc::clone(&bg_cloud_stop_task),
                }));

                self.runtime = Some(ActiveRuntime {
                    cfg,
                    route,
                    local_active_flag,
                    stop_tx,
                    watcher_task: Some(watcher_task),
                    cloud_forward_task: Some(cloud_forward_task),
                    local_forward_task,
                    bg_cloud_stop_task,
                    reconnect_buffer,
                    health_rx,
                    outer_tx,
                });

                Ok(outer_rx)
            }
            Err(cloud_err) => {
                // Initial Cloud connect failed -> attempt immediate Local STT failover.
                let reason = format!("Cloud STT startup failed ({cloud_err})");
                let cfg_for_build = cfg.clone();
                let builder = Arc::clone(&self.local_builder);
                let build_res = tokio::task::spawn_blocking(move || builder(&cfg_for_build))
                    .await
                    .map_err(|err| {
                        SttError::EngineInitFailed(format!("local STT init task failed: {err}"))
                    })?;

                let mut local = match build_res {
                    Ok(local) => local,
                    Err(local_err) => {
                        emit_fallback_notice(
                            &self.on_fallback,
                            SttFallbackNotice {
                                from: SttMode::CloudWs,
                                to: SttMode::Local,
                                local_active: false,
                                reason: format!("{reason}; local STT unavailable: {local_err}"),
                            },
                        );
                        self.initial_cloud = Some(cloud);
                        return Err(local_err);
                    }
                };

                let local_rx = match local.start(session_id, cfg.clone()).await {
                    Ok(rx) => rx,
                    Err(local_err) => {
                        emit_fallback_notice(
                            &self.on_fallback,
                            SttFallbackNotice {
                                from: SttMode::CloudWs,
                                to: SttMode::Local,
                                local_active: false,
                                reason: format!("{reason}; local STT start failed: {local_err}"),
                            },
                        );
                        self.initial_cloud = Some(cloud);
                        return Err(local_err);
                    }
                };

                local_active_flag.store(true, Ordering::Release);
                let local_fwd = tokio::spawn(forward_local_events(local_rx, outer_tx.clone(), 0));
                *local_forward_task.lock().await = Some(local_fwd);

                emit_fallback_notice(
                    &self.on_fallback,
                    SttFallbackNotice {
                        from: SttMode::CloudWs,
                        to: SttMode::Local,
                        local_active: true,
                        reason,
                    },
                );

                // Retain unused cloud instance so provider can be restarted later if stopped.
                self.initial_cloud = Some(cloud);

                self.runtime = Some(ActiveRuntime {
                    cfg,
                    route: Arc::new(AsyncRwLock::new(RouteTarget::Local(local))),
                    local_active_flag,
                    stop_tx,
                    watcher_task: None,
                    cloud_forward_task: None,
                    local_forward_task,
                    bg_cloud_stop_task,
                    reconnect_buffer,
                    health_rx,
                    outer_tx,
                });

                Ok(outer_rx)
            }
        }
    }

    async fn push_audio(
        &self,
        channel: SpeakerChannel,
        timestamp_ms: u64,
        samples_16khz: &[f32],
    ) -> Result<(), SttError> {
        let rt = self.runtime.as_ref().ok_or(SttError::SessionNotStarted)?;
        if samples_16khz.is_empty() {
            return Ok(());
        }

        let route_guard = rt.route.read().await;
        match &*route_guard {
            RouteTarget::Stopped => Err(SttError::SessionNotStarted),
            RouteTarget::Local(local) => {
                local.push_audio(channel, timestamp_ms, samples_16khz).await
            }
            RouteTarget::Cloud(cloud) => {
                let health = rt.health_rx.borrow().clone();
                match health {
                    CloudConnectionHealth::Connected => {
                        if let Ok(mut buf) = rt.reconnect_buffer.lock() {
                            buf.clear();
                        }
                    }
                    CloudConnectionHealth::Reconnecting { .. }
                    | CloudConnectionHealth::DegradedExceeded { .. } => {
                        if let Ok(mut buf) = rt.reconnect_buffer.lock() {
                            buf.push(channel, timestamp_ms, samples_16khz);
                        }
                    }
                }
                cloud.push_audio(channel, timestamp_ms, samples_16khz).await
            }
        }
    }

    async fn switch_language(&mut self, language: LanguageMode) -> Result<(), SttError> {
        let rt = self.runtime.as_mut().ok_or(SttError::SessionNotStarted)?;
        rt.cfg.language = language;

        let mut route_guard = rt.route.write().await;
        match &mut *route_guard {
            RouteTarget::Stopped => Err(SttError::SessionNotStarted),
            RouteTarget::Local(local) => local.switch_language(language).await,
            RouteTarget::Cloud(cloud) => cloud.switch_language(language).await,
        }
    }

    async fn stop(&mut self) -> Result<(), SttError> {
        let mut rt = self.runtime.take().ok_or(SttError::SessionNotStarted)?;
        let _ = rt.stop_tx.send(true);

        if let Some(watcher) = rt.watcher_task.take() {
            let _ = watcher.await;
        }

        let target = {
            let mut guard = rt.route.write().await;
            std::mem::replace(&mut *guard, RouteTarget::Stopped)
        };

        let stop_res = match target {
            RouteTarget::Stopped => Ok(()),
            RouteTarget::Cloud(mut cloud) => {
                let res = cloud.stop().await;
                self.initial_cloud = Some(*cloud);
                res
            }
            RouteTarget::Local(mut local) => local.stop().await,
        };

        if let Some(bg) = rt.bg_cloud_stop_task.lock().await.take() {
            let _ = bg.await;
        }
        if let Some(fwd) = rt.cloud_forward_task.take() {
            let _ = fwd.await;
        }
        if let Some(fwd) = rt.local_forward_task.lock().await.take() {
            let _ = fwd.await;
        }

        drop(rt.outer_tx);
        stop_res
    }
}

struct WatcherParams {
    session_id: String,
    cfg: SttSessionConfig,
    health_rx: watch::Receiver<CloudConnectionHealth>,
    stop_rx: watch::Receiver<bool>,
    route: Arc<AsyncRwLock<RouteTarget>>,
    local_builder: LocalSttBuilder,
    on_fallback: Option<FallbackNoticeCallback>,
    local_active_flag: Arc<AtomicBool>,
    reconnect_buffer: Arc<Mutex<ReconnectBuffer>>,
    forward_guard: Arc<Mutex<ForwardGuard>>,
    switched_tx: watch::Sender<bool>,
    outer_tx: mpsc::Sender<TranscriptEvent>,
    local_forward_task: Arc<AsyncMutex<Option<JoinHandle<()>>>>,
    bg_cloud_stop_task: Arc<AsyncMutex<Option<JoinHandle<()>>>>,
}

async fn run_health_failover_watcher(mut params: WatcherParams) {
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
                    let cfg_clone = params.cfg.clone();
                    let builder = Arc::clone(&params.local_builder);
                    let build_res = tokio::task::spawn_blocking(move || builder(&cfg_clone)).await;

                    match build_res {
                        Ok(Ok(mut local)) => {
                            match local.start(&params.session_id, params.cfg.clone()).await {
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

async fn forward_cloud_events(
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

async fn forward_local_events(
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

fn emit_fallback_notice(cb: &Option<FallbackNoticeCallback>, notice: SttFallbackNotice) {
    if let Some(callback) = cb {
        callback(notice);
    }
}
