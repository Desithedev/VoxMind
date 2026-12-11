//! Desktop application settings retrieval, validation, secret-store updates, and JSON persistence.

use std::sync::PoisonError;

use core_types::{LanguageMode, SessionState, SttMode, VietnameseLocalPipeline};
use storage_export::SecretStore;
use stt_engine::validate_cloud_ws_url;

use crate::dto::{AppSettingsDto, LlmProfileDto, LlmProviderKindDto, SaveAppSettingsInput};
use crate::error::AppError;

use super::{AppPaths, SessionManager};

impl SessionManager {
    /// Returns sanitized application settings (with `has_api_key` flags refreshed from [`SecretStore`]).
    #[must_use]
    pub fn get_settings(&self) -> AppSettingsDto {
        let mut settings = self
            .settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        refresh_secret_flags(&mut settings, self.secrets.as_ref());
        settings
    }

    /// Persists settings to disk and stores any supplied API keys exclusively in [`SecretStore`].
    ///
    /// # Errors
    ///
    /// Returns [`AppError::InvalidInput`], [`AppError::SecretStore`], or [`AppError::Io`] on validation or write failure.
    pub async fn save_settings(
        &self,
        input: SaveAppSettingsInput,
    ) -> Result<AppSettingsDto, AppError> {
        let mut next = input.settings;
        next.models_dir = next.models_dir.trim().to_owned();
        if next.models_dir.is_empty() {
            next.models_dir = self.paths.models_dir.display().to_string();
        }
        next.export_dir = next.export_dir.trim().to_owned();
        if next.export_dir.is_empty() {
            next.export_dir = self.paths.export_dir.display().to_string();
        }

        live_agent::validate_base_url(&next.fast_llm.base_url)?;
        live_agent::validate_base_url(&next.strong_llm.base_url)?;

        next.cloud_stt_endpoint_override = next
            .cloud_stt_endpoint_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        if let Some(ref endpoint) = next.cloud_stt_endpoint_override {
            validate_cloud_ws_url(endpoint)
                .map_err(|err| AppError::InvalidInput(err.to_string()))?;
        }

        apply_optional_secret(
            self.secrets.as_ref(),
            &next.fast_llm.secret_ref,
            input.fast_llm_api_key.as_deref(),
        )?;
        apply_optional_secret(
            self.secrets.as_ref(),
            &next.strong_llm.secret_ref,
            input.strong_llm_api_key.as_deref(),
        )?;
        apply_optional_secret(
            self.secrets.as_ref(),
            &next.cloud_stt_secret_ref,
            input.cloud_stt_api_key.as_deref(),
        )?;

        refresh_secret_flags(&mut next, self.secrets.as_ref());
        persist_settings(&self.paths, &next).await?;

        {
            let mut guard = self.settings.lock().unwrap_or_else(PoisonError::into_inner);
            *guard = next.clone();
        }
        let fast_api_key = self
            .secrets
            .get_secret(&next.fast_llm.secret_ref)?
            .unwrap_or_default();
        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(active) = &guard.active {
                active
                    .orchestrator
                    .update_fast_profile(next.fast_llm.to_live_profile(), fast_api_key);
            }
            if !matches!(
                guard.state,
                SessionState::Recording | SessionState::Paused | SessionState::Finalizing
            ) {
                guard.stt_mode = next.stt_mode;
                guard.language_mode = next.language_mode;
            }
        }
        Ok(next)
    }
}

fn default_settings(paths: &AppPaths) -> AppSettingsDto {
    AppSettingsDto {
        stt_mode: SttMode::Local,
        cloud_stt_provider: core_types::CloudSttProviderKind::DeepgramNova,
        language_mode: LanguageMode::Vietnamese,
        vi_pipeline: VietnameseLocalPipeline::MitMoonshineStreaming,
        non_commercial_license_accepted: false,
        selected_input_device_id: None,
        selected_output_device_id: None,
        aec_enabled: true,
        headphone_mode: false,
        noise_suppression: true,
        agc_enabled: true,
        record_audio_wav: true,
        models_dir: paths.models_dir.display().to_string(),
        export_dir: paths.export_dir.display().to_string(),
        fast_llm: LlmProfileDto {
            id: "fast".to_owned(),
            name: "Fast Live LLM (Ollama)".to_owned(),
            provider: LlmProviderKindDto::OpenAiCompatible,
            base_url: "http://localhost:11434/v1".to_owned(),
            model: "qwen2.5:7b".to_owned(),
            secret_ref: "llm-fast-api-key".to_owned(),
            temperature: 0.2,
            max_tokens: 1024,
            has_api_key: false,
        },
        strong_llm: LlmProfileDto {
            id: "strong".to_owned(),
            name: "Strong Post-Call LLM".to_owned(),
            provider: LlmProviderKindDto::OpenAiCompatible,
            base_url: "http://localhost:11434/v1".to_owned(),
            model: "qwen2.5:14b".to_owned(),
            secret_ref: "llm-strong-api-key".to_owned(),
            temperature: 0.2,
            max_tokens: 2048,
            has_api_key: false,
        },
        cloud_stt_secret_ref: "cloud-stt-api-key".to_owned(),
        cloud_stt_endpoint_override: None,
        has_cloud_stt_api_key: false,
    }
}

pub(super) async fn load_or_default_settings(paths: &AppPaths) -> AppSettingsDto {
    let path = paths.settings_path();
    match tokio::fs::read_to_string(&path).await {
        Ok(raw) => serde_json::from_str(&raw).unwrap_or_else(|_| default_settings(paths)),
        Err(_) => default_settings(paths),
    }
}

pub(super) async fn persist_settings(
    paths: &AppPaths,
    settings: &AppSettingsDto,
) -> Result<(), AppError> {
    tokio::fs::create_dir_all(&paths.config_dir).await?;
    let mut sanitized = settings.clone();
    // Never serialize transient secret flags as truth on disk; keep flags clean.
    sanitized.fast_llm.has_api_key = false;
    sanitized.strong_llm.has_api_key = false;
    sanitized.has_cloud_stt_api_key = false;
    let json = serde_json::to_string_pretty(&sanitized)
        .map_err(|err| AppError::Internal(format!("serialize settings: {err}")))?;
    tokio::fs::write(paths.settings_path(), json.as_bytes()).await?;
    Ok(())
}

pub(super) fn refresh_secret_flags(settings: &mut AppSettingsDto, secrets: &dyn SecretStore) {
    settings.fast_llm.has_api_key = secrets
        .has_secret(&settings.fast_llm.secret_ref)
        .unwrap_or(false);
    settings.strong_llm.has_api_key = secrets
        .has_secret(&settings.strong_llm.secret_ref)
        .unwrap_or(false);
    settings.has_cloud_stt_api_key = secrets
        .has_secret(&settings.cloud_stt_secret_ref)
        .unwrap_or(false);
}

fn apply_optional_secret(
    secrets: &dyn SecretStore,
    secret_ref: &str,
    maybe_secret: Option<&str>,
) -> Result<(), AppError> {
    let Some(raw) = maybe_secret else {
        return Ok(());
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        secrets.delete_secret(secret_ref)?;
    } else {
        secrets.set_secret(secret_ref, trimmed)?;
    }
    Ok(())
}
