//! Pre-call audio device enumeration and dual-channel RMS preview capture.

use std::sync::{Arc, PoisonError};

use audio_capture::{AudioCaptureEngine, DspConfig};
use core_types::SessionState;
use tokio::sync::watch;

use crate::dto::AudioDevicesDto;
use crate::error::AppError;
use crate::events::{AudioMeterEvent, SessionRuntimeEvent};

use super::pipeline::{take_audio_rx, take_meter_rx};
use super::{PreviewCaptureState, SessionManager};

impl SessionManager {
    /// Enumerates available audio microphone and system loopback devices.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Audio`] if OS audio device enumeration fails.
    pub fn list_audio_devices(&self) -> Result<AudioDevicesDto, AppError> {
        let inputs = self.audio_backend.list_input_devices()?;
        let outputs = self.audio_backend.list_output_devices()?;
        Ok(AudioDevicesDto { inputs, outputs })
    }

    /// Starts pre-call dual-channel RMS metering preview without writing audio to disk or STT.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::SessionAlreadyActive`] if a live call is active, or
    /// [`AppError::Audio`] if opening audio preview devices fails.
    pub async fn start_audio_preview(
        &self,
        input_device_id: Option<String>,
        output_device_id: Option<String>,
    ) -> Result<(), AppError> {
        let _gate = self.transition_gate.lock().await;
        self.stop_preview_internal().await;

        let (dsp_cfg, fallback_in, fallback_out, state) = {
            let s = self
                .settings
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            let g = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            (
                DspConfig {
                    aec_enabled: s.aec_enabled,
                    headphone_mode: s.headphone_mode,
                    noise_suppression: s.noise_suppression,
                    agc_enabled: s.agc_enabled,
                },
                s.selected_input_device_id,
                s.selected_output_device_id,
                g.state,
            )
        };

        if matches!(
            state,
            SessionState::Recording | SessionState::Paused | SessionState::Finalizing
        ) {
            return Err(AppError::SessionAlreadyActive);
        }

        let input = input_device_id.or(fallback_in);
        let output = output_device_id.or(fallback_out);
        let mut capture = AudioCaptureEngine::start(
            Arc::clone(&self.audio_backend),
            input.as_deref(),
            output.as_deref(),
            dsp_cfg,
            None,
        )?;

        let Some(mut audio_rx) = take_audio_rx(&mut capture) else {
            return Err(AppError::Internal(
                "preview audio receiver unavailable".to_owned(),
            ));
        };
        let Some(mut meter_rx) = take_meter_rx(&mut capture) else {
            return Err(AppError::Internal(
                "preview meter receiver unavailable".to_owned(),
            ));
        };

        let (stop_tx, mut stop_rx) = watch::channel(false);
        let sink = Arc::clone(&self.event_sink);
        let meter_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = stop_rx.changed() => {
                        if *stop_rx.borrow() {
                            break;
                        }
                    }
                    maybe_meter = meter_rx.recv() => {
                        match maybe_meter {
                            Some(reading) => sink.emit(SessionRuntimeEvent::AudioMeter(AudioMeterEvent { reading })),
                            None => break,
                        }
                    }
                    maybe_audio = audio_rx.recv() => {
                        if maybe_audio.is_none() {
                            break;
                        }
                    }
                }
            }
        });

        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        guard.preview = Some(PreviewCaptureState {
            stop_tx,
            capture: Some(capture),
            meter_task: Some(meter_task),
        });
        Ok(())
    }

    /// Stops any active pre-call audio meter preview.
    pub async fn stop_audio_preview(&self) {
        let _gate = self.transition_gate.lock().await;
        self.stop_preview_internal().await;
    }

    pub(super) async fn stop_preview_internal(&self) {
        let preview = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.preview.take()
        };
        if let Some(mut p) = preview {
            let _ = p.stop_tx.send(true);
            if let Some(capture) = p.capture.take() {
                let _ = tokio::task::spawn_blocking(move || capture.stop()).await;
            }
            if let Some(task) = p.meter_task.take() {
                let _ = task.await;
            }
        }
    }
}
