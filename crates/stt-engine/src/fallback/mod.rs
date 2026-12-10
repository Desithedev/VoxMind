//! Seamless Cloud-to-Local STT failover orchestrator with bounded outage audio replay
//! and monotonic `segment_id` remapping.

mod buffer;
mod watcher;

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use core_types::{LanguageMode, SpeakerChannel, SttMode, TranscriptEvent};
use tokio::sync::{mpsc, watch, Mutex as AsyncMutex, RwLock as AsyncRwLock};
use tokio::task::JoinHandle;

use crate::cloud::{CloudConnectionHealth, CloudWsSttProvider};
use crate::error::SttError;
use crate::provider::{SttSessionConfig, TranscriptionProvider};

use self::buffer::{ForwardGuard, ReconnectBuffer, RouteTarget};
use self::watcher::{
    emit_fallback_notice, forward_cloud_events, forward_local_events, run_health_failover_watcher,
    WatcherParams,
};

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

struct ActiveRuntime {
    cfg: Arc<Mutex<SttSessionConfig>>,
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
/// channel is buffered in a bounded `VecDeque` and replayed into Local STT on switchover,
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

                let shared_cfg = Arc::new(Mutex::new(cfg));
                let watcher_task = tokio::spawn(run_health_failover_watcher(WatcherParams {
                    session_id: session_id.to_owned(),
                    cfg: Arc::clone(&shared_cfg),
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
                    cfg: shared_cfg,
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

                self.initial_cloud = Some(cloud);

                self.runtime = Some(ActiveRuntime {
                    cfg: Arc::new(Mutex::new(cfg)),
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
        if let Ok(mut guard) = rt.cfg.lock() {
            guard.language = language;
        }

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
