//! Cloud WebSocket STT configuration, URL security validation, PCM16 conversion, and TLS setup.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use core_types::CloudSttProviderKind;
use http::HeaderValue;
use tokio_tungstenite::Connector;
use url::{Host, Url};

use crate::error::{redact_secret, SttError};

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_RECONNECT_BACKOFF_INITIAL: Duration = Duration::from_millis(250);
const DEFAULT_RECONNECT_BACKOFF_MAX: Duration = Duration::from_secs(2);
const DEFAULT_FALLBACK_DISCONNECT_THRESHOLD: Duration = Duration::from_secs(5);

/// Converts normalized `[-1.0, 1.0]` `f32` audio samples into little-endian 16-bit signed PCM.
///
/// Finite samples outside `[-1.0, 1.0]` are clamped; `NaN` and `+/-Inf` map to `0i16`.
#[must_use]
pub fn f32_to_pcm16_le(samples: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len().saturating_mul(2));
    for &sample in samples {
        let pcm = if sample.is_finite() {
            let clamped = sample.clamp(-1.0_f32, 1.0_f32);
            (clamped * f32::from(i16::MAX)).round() as i16
        } else {
            0i16
        };
        out.extend_from_slice(&pcm.to_le_bytes());
    }
    out
}

/// Validates a Cloud STT WebSocket URL.
///
/// Accepts `wss://` (any valid host) or plaintext `ws://` strictly on loopback hosts
/// (`127.0.0.1`, `localhost`, `[::1]`). Rejects remote plaintext `ws://`, non-WebSocket
/// schemes, missing hosts, and embedded userinfo credentials.
///
/// # Errors
///
/// Returns [`SttError::InvalidCloudConfig`] if the URL is empty, malformed, uses an
/// unsupported scheme, embeds credentials, or uses plaintext `ws://` on a non-loopback host.
pub fn validate_cloud_ws_url(raw: &str) -> Result<Url, SttError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SttError::InvalidCloudConfig(
            "cloud WebSocket URL must not be empty".to_owned(),
        ));
    }

    let parsed = Url::parse(trimmed).map_err(|err| {
        SttError::InvalidCloudConfig(redact_secret(
            &format!("malformed cloud WebSocket URL: {err}"),
            "",
        ))
    })?;

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(SttError::InvalidCloudConfig(
            "cloud WebSocket URL must not embed username/password credentials".to_owned(),
        ));
    }

    if !parsed.has_host() || parsed.host_str().is_none_or(str::is_empty) {
        return Err(SttError::InvalidCloudConfig(
            "cloud WebSocket URL must include a host".to_owned(),
        ));
    }

    match parsed.scheme() {
        "wss" => Ok(parsed),
        "ws" => {
            if is_loopback_host(&parsed) {
                Ok(parsed)
            } else {
                Err(SttError::InvalidCloudConfig(
                    "plaintext ws:// is permitted only on loopback hosts (localhost, 127.0.0.1, [::1]); use wss:// for remote endpoints".to_owned(),
                ))
            }
        }
        other => Err(SttError::InvalidCloudConfig(format!(
            "unsupported WebSocket scheme `{other}`, expected wss or loopback ws"
        ))),
    }
}

fn is_loopback_host(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// Configuration for [`crate::cloud::CloudWsSttProvider`].
///
/// [`fmt::Debug`] implementation redacts [`Self::api_key`] so secrets never leak in logs.
#[derive(Clone, PartialEq, Eq)]
pub struct CloudSttConfig {
    /// Target cloud STT provider dialect.
    pub provider: CloudSttProviderKind,
    /// Provider API key (stored in OS keyring by desktop callers, never logged).
    pub api_key: String,
    /// Optional custom WebSocket URL overriding the provider default (e.g. local proxy or test server).
    pub endpoint_override: Option<String>,
    /// Optional provider-specific model name override.
    pub model: Option<String>,
    /// Handshake timeout per WebSocket connection attempt.
    pub connect_timeout: Duration,
    /// Initial backoff delay before reconnecting after an unexpected disconnect.
    pub reconnect_backoff_initial: Duration,
    /// Maximum exponential backoff delay between reconnect attempts.
    pub reconnect_backoff_max: Duration,
    /// Continuous disconnect duration after which health transitions to [`CloudConnectionHealth::DegradedExceeded`].
    pub fallback_disconnect_threshold: Duration,
}

impl Default for CloudSttConfig {
    fn default() -> Self {
        Self {
            provider: CloudSttProviderKind::DeepgramNova,
            api_key: String::new(),
            endpoint_override: None,
            model: None,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            reconnect_backoff_initial: DEFAULT_RECONNECT_BACKOFF_INITIAL,
            reconnect_backoff_max: DEFAULT_RECONNECT_BACKOFF_MAX,
            fallback_disconnect_threshold: DEFAULT_FALLBACK_DISCONNECT_THRESHOLD,
        }
    }
}

impl fmt::Debug for CloudSttConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let key_marker = if self.api_key.is_empty() {
            "<empty>"
        } else {
            "[REDACTED]"
        };
        let sanitized_override = self
            .endpoint_override
            .as_deref()
            .map(|u| redact_secret(u, &self.api_key));
        f.debug_struct("CloudSttConfig")
            .field("provider", &self.provider)
            .field("api_key", &key_marker)
            .field("endpoint_override", &sanitized_override)
            .field("model", &self.model)
            .field("connect_timeout", &self.connect_timeout)
            .field("reconnect_backoff_initial", &self.reconnect_backoff_initial)
            .field("reconnect_backoff_max", &self.reconnect_backoff_max)
            .field(
                "fallback_disconnect_threshold",
                &self.fallback_disconnect_threshold,
            )
            .finish()
    }
}

/// Live connection health observed across the dual `You`/`Them` Cloud STT WebSocket streams.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloudConnectionHealth {
    /// Both `You` and `Them` WebSocket streams are connected.
    Connected,
    /// At least one stream disconnected and is actively attempting bounded reconnects.
    Reconnecting {
        /// Redacted diagnostic reason for the latest disconnect.
        last_error: String,
    },
    /// At least one stream remained disconnected continuously for at least `fallback_disconnect_threshold`.
    DegradedExceeded {
        /// Continuous outage duration in milliseconds.
        elapsed_ms: u64,
        /// Redacted diagnostic reason for the latest disconnect.
        last_error: String,
    },
}

pub(super) fn non_empty_override(cfg: &CloudSttConfig) -> Option<&str> {
    cfg.endpoint_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(super) fn validate_cloud_config(cfg: &CloudSttConfig) -> Result<(), SttError> {
    if cfg.api_key.trim().is_empty() {
        return Err(SttError::InvalidCloudConfig(
            "cloud STT api_key must not be empty".to_owned(),
        ));
    }
    if HeaderValue::from_str(cfg.api_key.trim()).is_err() {
        return Err(SttError::InvalidCloudConfig(
            "cloud STT api_key contains invalid HTTP header characters".to_owned(),
        ));
    }
    if let Some(override_url) = non_empty_override(cfg) {
        let _ = validate_cloud_ws_url(override_url)?;
    }
    Ok(())
}

pub(super) fn build_ring_tls_connector() -> Result<Connector, SttError> {
    let mut root_store = rustls::RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    #[expect(
        deprecated,
        reason = "explicit ring CryptoProvider required because Cargo.lock also contains aws-lc-rs"
    )]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls_config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|err| {
            SttError::CloudConnectionFailed(format!("failed to initialize TLS protocols: {err}"))
        })?
        .with_root_certificates(root_store)
        .with_no_client_auth();
    Ok(Connector::Rustls(Arc::new(tls_config)))
}
