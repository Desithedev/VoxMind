//! Error types for speech-to-text providers, manifest validation, cloud WebSocket streaming,
//! and model downloads, plus secret redaction helpers.

use std::path::PathBuf;

use thiserror::Error;

const REDACTED_MARKER: &str = "[REDACTED]";

/// Errors returned by [`crate::TranscriptionProvider`], model validation, local ASR backends,
/// cloud WebSocket streaming, and [`crate::ModelManager`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SttError {
    /// Selected an opt-in non-commercial model without explicit license acceptance.
    #[error("non-commercial license not accepted for model '{model_id}'")]
    LicenseNotAccepted {
        /// Manifest identifier of the model requiring explicit license acceptance.
        model_id: String,
    },

    /// Required model artifact was not found at the expected path.
    #[error("required model file missing: {}", path.display())]
    ModelFileMissing {
        /// Path of the missing model artifact.
        path: PathBuf,
    },

    /// Manifest identifier or relative model path attempted directory traversal or used an invalid path.
    #[error("invalid model path {}: {reason}", path.display())]
    InvalidModelPath {
        /// Offending model path or identifier.
        path: PathBuf,
        /// Explanation of why the path was rejected.
        reason: String,
    },

    /// Required model artifact exists on disk but is empty (0 bytes).
    #[error("model file is empty (0 bytes): {}", path.display())]
    ModelFileEmpty {
        /// Path of the empty model artifact.
        path: PathBuf,
    },

    /// Model artifact SHA-256 checksum did not match the manifest value.
    #[error(
        "model checksum mismatch at {}: expected {expected}, got {actual}",
        path.display()
    )]
    ModelChecksumMismatch {
        /// Path of the corrupted or mismatched model artifact.
        path: PathBuf,
        /// Expected SHA-256 hexadecimal digest.
        expected: String,
        /// Actual SHA-256 hexadecimal digest found on disk.
        actual: String,
    },

    /// Failed to initialize a VAD segmenter or ASR recognizer handle.
    #[error("failed to initialize STT engine: {0}")]
    EngineInitFailed(String),

    /// Failed to decode audio samples into transcript text.
    #[error("STT decoding failed: {0}")]
    DecodeFailed(String),

    /// Session-scoped operation was called before [`crate::TranscriptionProvider::start`].
    #[error("STT session has not been started")]
    SessionNotStarted,

    /// Invalid cloud STT URL, credential, or session configuration.
    #[error("invalid cloud STT configuration: {0}")]
    InvalidCloudConfig(String),

    /// Initial connection or WebSocket handshake to the cloud STT provider failed.
    #[error("cloud STT connection failed: {0}")]
    CloudConnectionFailed(String),

    /// Active cloud STT WebSocket connection disconnected or timed out.
    #[error("cloud STT disconnected: {0}")]
    CloudDisconnected(String),

    /// Downloading or validating a model artifact over HTTP/HTTPS failed.
    #[error("model download failed: {0}")]
    DownloadFailed(String),

    /// Model download was cancelled before completion.
    #[error("model download cancelled for '{model_id}'")]
    DownloadCancelled {
        /// Manifest identifier of the model whose download was cancelled.
        model_id: String,
    },
}

/// Redacts exact occurrences of `secret` as well as `Bearer <tok>`, `Token <tok>`,
/// `api_key=<tok>`, and `token=<tok>` credential patterns from diagnostic text.
#[must_use]
pub fn redact_secret(text: &str, secret: &str) -> String {
    let mut sanitized = if secret.is_empty() {
        text.to_owned()
    } else {
        let mut out = text.replace(secret, REDACTED_MARKER);
        let trimmed = secret.trim();
        if !trimmed.is_empty() && trimmed != secret {
            out = out.replace(trimmed, REDACTED_MARKER);
        }
        if let Ok(json_quoted) = serde_json::to_string(secret) {
            if let Some(escaped) = json_quoted
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
            {
                if !escaped.is_empty() && escaped != secret && escaped != trimmed {
                    out = out.replace(escaped, REDACTED_MARKER);
                }
            }
        }
        out
    };

    sanitized = redact_space_auth_scheme(&sanitized, "bearer");
    sanitized = redact_space_auth_scheme(&sanitized, "token");
    sanitized = redact_key_value_param(&sanitized, "api_key=", true);
    sanitized = redact_key_value_param(&sanitized, "api-key=", true);
    sanitized = redact_key_value_param(&sanitized, "token=", false);
    sanitized
}

fn redact_space_auth_scheme(text: &str, scheme_lower: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;

    while let Some(rel) = lower[cursor..].find(scheme_lower) {
        let kw_start = cursor + rel;
        let kw_end = kw_start + scheme_lower.len();
        let boundary_ok = kw_start == 0
            || !(bytes[kw_start - 1].is_ascii_alphanumeric() || bytes[kw_start - 1] == b'_');

        if !boundary_ok {
            out.push_str(&text[cursor..kw_end]);
            cursor = kw_end;
            continue;
        }

        let rest = &text[kw_end..];
        let spaces = rest.len() - rest.trim_start_matches([' ', '\t']).len();
        if spaces == 0 {
            out.push_str(&text[cursor..kw_end]);
            cursor = kw_end;
            continue;
        }

        let token_start = kw_end + spaces;
        let tail = &text[token_start..];
        let token_len = tail
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '"' | '\'' | ',' | ';' | ')' | '}' | ']' | '&')
            })
            .unwrap_or(tail.len());

        if token_len > 0 && !tail.starts_with(REDACTED_MARKER) {
            out.push_str(&text[cursor..token_start]);
            out.push_str(REDACTED_MARKER);
            cursor = token_start + token_len;
        } else {
            out.push_str(&text[cursor..token_start]);
            cursor = token_start;
        }
    }

    out.push_str(&text[cursor..]);
    out
}

fn redact_key_value_param(
    text: &str,
    prefix_lower: &str,
    disallow_underscore_before: bool,
) -> String {
    let lower = text.to_ascii_lowercase();
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;

    while let Some(rel) = lower[cursor..].find(prefix_lower) {
        let kw_start = cursor + rel;
        let value_start = kw_start + prefix_lower.len();
        let boundary_ok = kw_start == 0
            || (!bytes[kw_start - 1].is_ascii_alphanumeric()
                && (!disallow_underscore_before || bytes[kw_start - 1] != b'_'));

        if !boundary_ok {
            out.push_str(&text[cursor..value_start]);
            cursor = value_start;
            continue;
        }

        let tail = &text[value_start..];
        let value_len = tail
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(c, '&' | '#' | '"' | '\'' | ',' | ';' | ')' | '}' | ']')
            })
            .unwrap_or(tail.len());

        if value_len > 0 && !tail.starts_with(REDACTED_MARKER) {
            out.push_str(&text[cursor..value_start]);
            out.push_str(REDACTED_MARKER);
            cursor = value_start + value_len;
        } else {
            out.push_str(&text[cursor..value_start]);
            cursor = value_start;
        }
    }

    out.push_str(&text[cursor..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_secret_scrubs_exact_and_auth_patterns() {
        let raw = "Tiếng Việt Auth Bearer b_tok123, Token t_tok456, url?api_key=k_789&token=q_000&ok=1 raw=my_secret!";
        let scrubbed = redact_secret(raw, "my_secret!");
        assert!(!scrubbed.contains("b_tok123"));
        assert!(!scrubbed.contains("t_tok456"));
        assert!(!scrubbed.contains("k_789"));
        assert!(!scrubbed.contains("q_000"));
        assert!(!scrubbed.contains("my_secret!"));
        assert!(scrubbed.contains("Bearer [REDACTED]"));
        assert!(scrubbed.contains("Token [REDACTED]"));
        assert!(scrubbed.contains("api_key=[REDACTED]&token=[REDACTED]&ok=1"));
        assert_eq!(redact_secret(&scrubbed, "my_secret!"), scrubbed);
    }
}
