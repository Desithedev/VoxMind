//! Dual-channel Cloud WebSocket STT provider facade implementing [`TranscriptionProvider`].

use std::fmt;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use core_types::{LanguageMode, SpeakerChannel, TranscriptEvent};
use tokio::sync::{mpsc, watch, Mutex as AsyncMutex, Notify};
use tokio::task::JoinHandle;
use tokio_tungstenite::Connector;

use crate::cloud::config::{
    build_ring_tls_connector, f32_to_pcm16_le, validate_cloud_config, CloudConnectionHealth,
    CloudSttConfig,
};
use crate::cloud::dialect::{dialect_for_kind, CloudSttDialect};
use crate::cloud::health::{run_health_monitor, SharedHealthState};
use crate::cloud::worker::{spawn_channel_pair, AudioCmd, SpawnPairParams};
use crate::error::SttError;
use crate::provider::{SttSessionConfig, TranscriptionProvider};

const TRANSCRIPT_CHANNEL_CAPACITY: usize = 256;

struct ActiveSession {
    session_id: String,
    language: LanguageMode,
    tls_connector: Connector,
    transcript_tx: mpsc::Sender<TranscriptEvent>,
    you_tx: mpsc::Sender<AudioCmd>,
    them_tx: mpsc::Sender<AudioCmd>,
    you_task: JoinHandle<()>,
    them_task: JoinHandle<()>,
    health_monitor_task: JoinHandle<()>,
    health_state: Arc<Mutex<SharedHealthState>>,
    health_notify: Arc<Notify>,
}

/// Cloud WebSocket STT provider opening two independent speaker streams (`You` and `Them`)
/// backed by bounded `mpsc::channel(128)` queues for 100% deterministic channel separation.
pub struct CloudWsSttProvider {
    config: CloudSttConfig,
    dialect: Arc<dyn CloudSttDialect>,
    health_tx: watch::Sender<CloudConnectionHealth>,
    health_rx: watch::Receiver<CloudConnectionHealth>,
    next_segment_id: Arc<AtomicU64>,
    session: AsyncMutex<Option<ActiveSession>>,
    audio_senders: Mutex<Option<(mpsc::Sender<AudioCmd>, mpsc::Sender<AudioCmd>)>>,
}

impl fmt::Debug for CloudWsSttProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CloudWsSttProvider")
            .field("config", &self.config)
            .field("engine", &self.dialect.engine_name())
            .finish_non_exhaustive()
    }
}

impl CloudWsSttProvider {
    /// Validates `config` and constructs a [`CloudWsSttProvider`] using the built-in dialect factory.
    ///
    /// # Errors
    ///
    /// Returns [`SttError::InvalidCloudConfig`] if `api_key` is blank, contains invalid HTTP
    /// header bytes, or `endpoint_override` fails [`crate::cloud::validate_cloud_ws_url`].
    pub fn new(config: CloudSttConfig) -> Result<Self, SttError> {
        let dialect = dialect_for_kind(config.provider);
        Self::with_dialect(config, dialect)
    }

    /// Validates `config` and constructs a [`CloudWsSttProvider`] with an explicit [`CloudSttDialect`]
    /// adapter, allowing new or custom cloud STT protocols to be plugged in cleanly.
    ///
    /// # Errors
    ///
    /// Returns [`SttError::InvalidCloudConfig`] if `config` fails validation.
    pub fn with_dialect(
        config: CloudSttConfig,
        dialect: Arc<dyn CloudSttDialect>,
    ) -> Result<Self, SttError> {
        validate_cloud_config(&config)?;
        let (health_tx, health_rx) = watch::channel(CloudConnectionHealth::Reconnecting {
            last_error: "not started".to_owned(),
        });
        Ok(Self {
            config,
            dialect,
            health_tx,
            health_rx,
            next_segment_id: Arc::new(AtomicU64::new(1)),
            session: AsyncMutex::new(None),
            audio_senders: Mutex::new(None),
        })
    }

    /// Returns a watch receiver observing live [`CloudConnectionHealth`] across both speaker streams.
    #[must_use]
    pub fn health_receiver(&self) -> watch::Receiver<CloudConnectionHealth> {
        self.health_rx.clone()
    }

    /// Returns the validated configuration for this provider (with `Debug` redacting `api_key`).
    #[must_use]
    pub fn config(&self) -> &CloudSttConfig {
        &self.config
    }
}

#[async_trait]
impl TranscriptionProvider for CloudWsSttProvider {
    async fn start(
        &mut self,
        session_id: &str,
        cfg: SttSessionConfig,
    ) -> Result<mpsc::Receiver<TranscriptEvent>, SttError> {
        validate_cloud_config(&self.config)?;
        if self.session.lock().await.is_some() {
            let _ = self.stop().await;
        }

        let tls_connector = build_ring_tls_connector()?;
        let (transcript_tx, transcript_rx) = mpsc::channel(TRANSCRIPT_CHANNEL_CAPACITY);
        let health_state = Arc::new(Mutex::new(SharedHealthState::new()));
        let health_notify = Arc::new(Notify::new());

        let (you_tx, them_tx, you_task, them_task) = spawn_channel_pair(SpawnPairParams {
            session_id,
            language: cfg.language,
            cfg: &self.config,
            dialect: &self.dialect,
            tls_connector: &tls_connector,
            transcript_tx: &transcript_tx,
            next_segment_id: &self.next_segment_id,
            health_state: &health_state,
            health_notify: &health_notify,
        })
        .await?;

        let _ = self.health_tx.send(CloudConnectionHealth::Connected);
        let health_monitor_task = tokio::spawn(run_health_monitor(
            self.config.fallback_disconnect_threshold,
            Arc::clone(&health_state),
            Arc::clone(&health_notify),
            self.health_tx.clone(),
        ));

        {
            let mut senders_guard = self.audio_senders.lock().map_err(|_| {
                SttError::CloudConnectionFailed("audio sender lock poisoned".to_owned())
            })?;
            *senders_guard = Some((you_tx.clone(), them_tx.clone()));
        }

        let mut session_guard = self.session.lock().await;
        *session_guard = Some(ActiveSession {
            session_id: session_id.to_owned(),
            language: cfg.language,
            tls_connector,
            transcript_tx,
            you_tx,
            them_tx,
            you_task,
            them_task,
            health_monitor_task,
            health_state,
            health_notify,
        });

        Ok(transcript_rx)
    }

    async fn push_audio(
        &self,
        channel: SpeakerChannel,
        timestamp_ms: u64,
        samples_16khz: &[f32],
    ) -> Result<(), SttError> {
        if samples_16khz.is_empty() {
            return Ok(());
        }

        let tx = {
            let guard = self.audio_senders.lock().map_err(|_| {
                SttError::CloudDisconnected("audio sender lock poisoned".to_owned())
            })?;
            let (you_tx, them_tx) = guard.as_ref().ok_or(SttError::SessionNotStarted)?;
            match channel {
                SpeakerChannel::You => you_tx.clone(),
                SpeakerChannel::Them => them_tx.clone(),
            }
        };

        let pcm16 = f32_to_pcm16_le(samples_16khz);
        tx.send(AudioCmd::Samples {
            timestamp_ms,
            pcm16,
        })
        .await
        .map_err(|_| SttError::CloudDisconnected("cloud audio channel closed".to_owned()))
    }

    async fn switch_language(&mut self, language: LanguageMode) -> Result<(), SttError> {
        let mut guard = self.session.lock().await;
        let active = guard.as_mut().ok_or(SttError::SessionNotStarted)?;
        if active.language == language {
            return Ok(());
        }

        // Validate target request before tearing down active streams.
        let _ = self.dialect.build_request(&self.config, language)?;

        // Cleanly close existing dual WS connections while keeping the same transcript_tx open.
        if let Ok(mut senders_guard) = self.audio_senders.lock() {
            *senders_guard = None;
        }
        let _ = active.you_tx.send(AudioCmd::Stop).await;
        let _ = active.them_tx.send(AudioCmd::Stop).await;

        let old_you = std::mem::replace(&mut active.you_task, tokio::spawn(async {}));
        let old_them = std::mem::replace(&mut active.them_task, tokio::spawn(async {}));
        let _ = old_you.await;
        let _ = old_them.await;

        let (you_tx, them_tx, you_task, them_task) = match spawn_channel_pair(SpawnPairParams {
            session_id: &active.session_id,
            language,
            cfg: &self.config,
            dialect: &self.dialect,
            tls_connector: &active.tls_connector,
            transcript_tx: &active.transcript_tx,
            next_segment_id: &self.next_segment_id,
            health_state: &active.health_state,
            health_notify: &active.health_notify,
        })
        .await
        {
            Ok(pair) => pair,
            Err(err) => {
                drop(guard);
                let _ = self.stop().await;
                return Err(err);
            }
        };

        active.language = language;
        active.you_tx = you_tx.clone();
        active.them_tx = them_tx.clone();
        active.you_task = you_task;
        active.them_task = them_task;

        {
            let mut senders_guard = self.audio_senders.lock().map_err(|_| {
                SttError::CloudConnectionFailed("audio sender lock poisoned".to_owned())
            })?;
            *senders_guard = Some((you_tx, them_tx));
        }

        Ok(())
    }

    async fn stop(&mut self) -> Result<(), SttError> {
        {
            let mut senders_guard = self.audio_senders.lock().map_err(|_| {
                SttError::CloudDisconnected("audio sender lock poisoned".to_owned())
            })?;
            *senders_guard = None;
        }

        let active = {
            let mut guard = self.session.lock().await;
            guard.take().ok_or(SttError::SessionNotStarted)?
        };

        let _ = active.you_tx.send(AudioCmd::Stop).await;
        let _ = active.them_tx.send(AudioCmd::Stop).await;
        drop(active.you_tx);
        drop(active.them_tx);

        let _ = active.you_task.await;
        let _ = active.them_task.await;

        if let Ok(mut hs) = active.health_state.lock() {
            hs.stopped = true;
        }
        active.health_notify.notify_one();
        let _ = active.health_monitor_task.await;
        drop(active.transcript_tx);

        Ok(())
    }
}
