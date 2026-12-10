//! Per-channel WebSocket connection worker and reconnect loop.

use std::collections::VecDeque;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use core_types::{LanguageMode, SpeakerChannel, TranscriptEvent};
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, Notify};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{
    connect_async_tls_with_config, Connector, MaybeTlsStream, WebSocketStream,
};

use crate::cloud::config::CloudSttConfig;
use crate::cloud::dialect::{CloudSttDialect, DialectParseState};
use crate::cloud::health::{mark_channel_disconnected, SharedHealthState};
use crate::error::{redact_secret, SttError};

const AUDIO_QUEUE_CAPACITY: usize = 128;
const STOP_DRAIN_TIMEOUT: Duration = Duration::from_millis(1_500);

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub(super) enum AudioCmd {
    Samples { timestamp_ms: u64, pcm16: Vec<u8> },
    Stop,
}

pub(super) struct SpawnPairParams<'a> {
    pub(super) session_id: &'a str,
    pub(super) language: LanguageMode,
    pub(super) cfg: &'a CloudSttConfig,
    pub(super) dialect: &'a Arc<dyn CloudSttDialect>,
    pub(super) tls_connector: &'a Connector,
    pub(super) transcript_tx: &'a mpsc::Sender<TranscriptEvent>,
    pub(super) next_segment_id: &'a Arc<AtomicU64>,
    pub(super) health_state: &'a Arc<Mutex<SharedHealthState>>,
    pub(super) health_notify: &'a Arc<Notify>,
}

async fn connect_and_init_stream(
    dialect: &dyn CloudSttDialect,
    cfg: &CloudSttConfig,
    language: LanguageMode,
    tls_connector: &Connector,
) -> Result<WsStream, SttError> {
    let request = dialect.build_request(cfg, language)?;
    let use_tls = request.uri().scheme_str() == Some("wss");
    let connector = if use_tls {
        tls_connector.clone()
    } else {
        Connector::Plain
    };

    let connect_fut = connect_async_tls_with_config(request, None, true, Some(connector));
    let (mut ws, _resp) = tokio::time::timeout(cfg.connect_timeout, connect_fut)
        .await
        .map_err(|_| {
            SttError::CloudConnectionFailed(format!(
                "cloud WebSocket handshake timed out after {}ms",
                cfg.connect_timeout.as_millis()
            ))
        })?
        .map_err(|err| {
            SttError::CloudConnectionFailed(redact_secret(&err.to_string(), &cfg.api_key))
        })?;

    if let Some(init_msg) = dialect.initial_message(cfg, language) {
        tokio::time::timeout(cfg.connect_timeout, ws.send(init_msg))
            .await
            .map_err(|_| {
                SttError::CloudConnectionFailed("cloud STT handshake message timed out".to_owned())
            })?
            .map_err(|err| {
                SttError::CloudConnectionFailed(redact_secret(&err.to_string(), &cfg.api_key))
            })?;
    }

    Ok(ws)
}

pub(super) async fn spawn_channel_pair(
    params: SpawnPairParams<'_>,
) -> Result<
    (
        mpsc::Sender<AudioCmd>,
        mpsc::Sender<AudioCmd>,
        JoinHandle<()>,
        JoinHandle<()>,
    ),
    SttError,
> {
    let (you_ws, them_ws) = tokio::try_join!(
        connect_and_init_stream(
            params.dialect.as_ref(),
            params.cfg,
            params.language,
            params.tls_connector
        ),
        connect_and_init_stream(
            params.dialect.as_ref(),
            params.cfg,
            params.language,
            params.tls_connector
        ),
    )?;

    if let Ok(mut guard) = params.health_state.lock() {
        guard.set_connected(SpeakerChannel::You);
        guard.set_connected(SpeakerChannel::Them);
    }
    params.health_notify.notify_one();

    let (you_tx, you_rx) = mpsc::channel(AUDIO_QUEUE_CAPACITY);
    let (them_tx, them_rx) = mpsc::channel(AUDIO_QUEUE_CAPACITY);

    let you_task = tokio::spawn(run_channel_worker(
        you_ws,
        ChannelWorkerParams {
            channel: SpeakerChannel::You,
            session_id: params.session_id.to_owned(),
            language: params.language,
            cfg: params.cfg.clone(),
            dialect: Arc::clone(params.dialect),
            tls_connector: params.tls_connector.clone(),
            audio_rx: you_rx,
            transcript_tx: params.transcript_tx.clone(),
            next_segment_id: Arc::clone(params.next_segment_id),
            health_state: Arc::clone(params.health_state),
            health_notify: Arc::clone(params.health_notify),
        },
    ));

    let them_task = tokio::spawn(run_channel_worker(
        them_ws,
        ChannelWorkerParams {
            channel: SpeakerChannel::Them,
            session_id: params.session_id.to_owned(),
            language: params.language,
            cfg: params.cfg.clone(),
            dialect: Arc::clone(params.dialect),
            tls_connector: params.tls_connector.clone(),
            audio_rx: them_rx,
            transcript_tx: params.transcript_tx.clone(),
            next_segment_id: Arc::clone(params.next_segment_id),
            health_state: Arc::clone(params.health_state),
            health_notify: Arc::clone(params.health_notify),
        },
    ));

    Ok((you_tx, them_tx, you_task, them_task))
}

struct ChannelWorkerParams {
    channel: SpeakerChannel,
    session_id: String,
    language: LanguageMode,
    cfg: CloudSttConfig,
    dialect: Arc<dyn CloudSttDialect>,
    tls_connector: Connector,
    audio_rx: mpsc::Receiver<AudioCmd>,
    transcript_tx: mpsc::Sender<TranscriptEvent>,
    next_segment_id: Arc<AtomicU64>,
    health_state: Arc<Mutex<SharedHealthState>>,
    health_notify: Arc<Notify>,
}

async fn run_channel_worker(initial_ws: WsStream, mut params: ChannelWorkerParams) {
    let mut current_ws = Some(initial_ws);
    let mut parse_state = DialectParseState::default();
    let mut pending_reconnect: VecDeque<(u64, Vec<u8>)> = VecDeque::new();

    loop {
        if let Some(ws) = current_ws.take() {
            let (mut ws_sink, mut ws_read) = ws.split();
            let mut sent_frames: u64 = 0;
            let mut pre_disconnect: Option<String> = None;

            while let Some((ts_ms, pcm16)) = pending_reconnect.pop_front() {
                parse_state.last_audio_timestamp_ms = ts_ms;
                let msg = params.dialect.encode_audio(pcm16);
                if let Err(err) = ws_sink.send(msg).await {
                    pre_disconnect = Some(redact_secret(&err.to_string(), &params.cfg.api_key));
                    break;
                }
                sent_frames = sent_frames.saturating_add(1);
            }

            let disconnect_reason: Option<String> = if let Some(reason) = pre_disconnect {
                Some(reason)
            } else {
                loop {
                    tokio::select! {
                        maybe_cmd = params.audio_rx.recv() => {
                            match maybe_cmd {
                                None | Some(AudioCmd::Stop) => {
                                    if let Some(stop_msg) = params.dialect.stop_message(sent_frames) {
                                        let _ = ws_sink.send(stop_msg).await;
                                    }
                                    let _ = ws_sink.flush().await;
                                    drain_trailing_messages(
                                        &mut ws_read,
                                        &params,
                                        &mut parse_state,
                                    ).await;
                                    let _ = ws_sink.send(Message::Close(None)).await;
                                    let _ = ws_sink.close().await;
                                    return;
                                }
                                Some(AudioCmd::Samples { timestamp_ms, pcm16 }) => {
                                    parse_state.last_audio_timestamp_ms = timestamp_ms;
                                    let msg = params.dialect.encode_audio(pcm16);
                                    if let Err(err) = ws_sink.send(msg).await {
                                        break Some(redact_secret(&err.to_string(), &params.cfg.api_key));
                                    }
                                    sent_frames = sent_frames.saturating_add(1);
                                }
                            }
                        }
                        maybe_msg = ws_read.next() => {
                            match maybe_msg {
                                Some(Ok(Message::Text(txt))) => {
                                    match params.dialect.parse_server_text(
                                        txt.as_str(),
                                        &mut parse_state,
                                        params.channel,
                                        &params.session_id,
                                        params.language,
                                        &params.next_segment_id,
                                    ) {
                                        Ok(events) => {
                                            for ev in events {
                                                if params.transcript_tx.send(ev).await.is_err() {
                                                    return;
                                                }
                                            }
                                        }
                                        Err(err_msg) => {
                                            break Some(redact_secret(&err_msg, &params.cfg.api_key));
                                        }
                                    }
                                }
                                Some(Ok(Message::Ping(payload))) => {
                                    if let Err(err) = ws_sink.send(Message::Pong(payload)).await {
                                        break Some(redact_secret(&err.to_string(), &params.cfg.api_key));
                                    }
                                }
                                Some(Ok(Message::Close(_))) | None => {
                                    break Some("remote WebSocket closed".to_owned());
                                }
                                Some(Ok(_)) => {}
                                Some(Err(err)) => {
                                    break Some(redact_secret(&err.to_string(), &params.cfg.api_key));
                                }
                            }
                        }
                    }
                }
            };

            if let Some(reason) = disconnect_reason {
                parse_state.reset_active_utterance();
                mark_channel_disconnected(
                    &params.health_state,
                    &params.health_notify,
                    params.channel,
                    reason,
                );
            }
        }

        // Reconnect loop with bounded backoff while continuing to drain audio_rx so push_audio never deadlocks.
        let mut backoff = params
            .cfg
            .reconnect_backoff_initial
            .max(Duration::from_millis(10));
        let max_backoff = params.cfg.reconnect_backoff_max.max(backoff);

        loop {
            let sleep_fut = tokio::time::sleep(backoff);
            tokio::pin!(sleep_fut);
            let mut should_stop = false;

            loop {
                tokio::select! {
                    () = &mut sleep_fut => break,
                    maybe_cmd = params.audio_rx.recv() => {
                        match maybe_cmd {
                            None | Some(AudioCmd::Stop) => {
                                should_stop = true;
                                break;
                            }
                            Some(AudioCmd::Samples { timestamp_ms, pcm16 }) => {
                                if pending_reconnect.len() >= AUDIO_QUEUE_CAPACITY {
                                    pending_reconnect.pop_front();
                                }
                                pending_reconnect.push_back((timestamp_ms, pcm16));
                            }
                        }
                    }
                }
            }

            if should_stop {
                return;
            }

            let connect_fut = connect_and_init_stream(
                params.dialect.as_ref(),
                &params.cfg,
                params.language,
                &params.tls_connector,
            );
            tokio::pin!(connect_fut);

            let connect_result = loop {
                tokio::select! {
                    res = &mut connect_fut => break Some(res),
                    maybe_cmd = params.audio_rx.recv() => {
                        match maybe_cmd {
                            None | Some(AudioCmd::Stop) => break None,
                            Some(AudioCmd::Samples { timestamp_ms, pcm16 }) => {
                                if pending_reconnect.len() >= AUDIO_QUEUE_CAPACITY {
                                    pending_reconnect.pop_front();
                                }
                                pending_reconnect.push_back((timestamp_ms, pcm16));
                            }
                        }
                    }
                }
            };

            match connect_result {
                None => return,
                Some(Ok(new_ws)) => {
                    if let Ok(mut guard) = params.health_state.lock() {
                        guard.set_connected(params.channel);
                    }
                    params.health_notify.notify_one();
                    current_ws = Some(new_ws);
                    break;
                }
                Some(Err(err)) => {
                    let msg = redact_secret(&err.to_string(), &params.cfg.api_key);
                    mark_channel_disconnected(
                        &params.health_state,
                        &params.health_notify,
                        params.channel,
                        msg,
                    );
                    backoff = backoff.saturating_mul(2).min(max_backoff);
                }
            }
        }
    }
}

async fn drain_trailing_messages<S>(
    ws_read: &mut S,
    params: &ChannelWorkerParams,
    parse_state: &mut DialectParseState,
) where
    S: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    let deadline = tokio::time::Instant::now() + STOP_DRAIN_TIMEOUT;
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let remaining = deadline.saturating_duration_since(now);
        let Ok(maybe_msg) = tokio::time::timeout(remaining, ws_read.next()).await else {
            break;
        };
        match maybe_msg {
            Some(Ok(Message::Text(txt))) => {
                if let Ok(events) = params.dialect.parse_server_text(
                    txt.as_str(),
                    parse_state,
                    params.channel,
                    &params.session_id,
                    params.language,
                    &params.next_segment_id,
                ) {
                    for ev in events {
                        if params.transcript_tx.send(ev).await.is_err() {
                            return;
                        }
                    }
                }
            }
            Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
            Some(Ok(_)) => {}
        }
    }
}
