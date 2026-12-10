//! Session lifecycle, audio device preview, language switching, and compact window IPC commands.

use core_types::LanguageMode;
use tauri::{LogicalSize, Size, State, WebviewWindow};

use crate::dto::{
    AudioDevicesDto, BootstrapStateDto, MeetingDetailDto, SessionSnapshotDto, StartMeetingRequest,
};
use crate::error::AppError;

use super::SharedSessionManager;

/// Returns the initial desktop state snapshot including crash recovery, settings, devices, and history.
///
/// # Errors
///
/// Propagates [`AppError`] if loading initial devices, webhooks, or meetings fails.
#[tauri::command]
#[specta::specta]
pub async fn bootstrap_state(
    manager: State<'_, SharedSessionManager>,
) -> Result<BootstrapStateDto, AppError> {
    manager.bootstrap_state().await
}

/// Transitions the session lifecycle into `PreCallReady`.
///
/// # Errors
///
/// Returns [`AppError::InvalidState`] if a call is currently recording or finalizing.
#[tauri::command]
#[specta::specta]
pub async fn enter_pre_call(
    manager: State<'_, SharedSessionManager>,
) -> Result<SessionSnapshotDto, AppError> {
    manager.enter_pre_call().await
}

/// Dismisses startup crash recovery notice and resets idle state.
///
/// # Errors
///
/// Returns [`AppError::InvalidState`] if a recording session is currently active.
#[tauri::command]
#[specta::specta]
pub async fn dismiss_recovery(
    manager: State<'_, SharedSessionManager>,
) -> Result<SessionSnapshotDto, AppError> {
    manager.dismiss_recovery().await
}

/// Lists available audio input (microphone) and output (loopback) devices.
///
/// # Errors
///
/// Returns [`AppError::Audio`] if OS device enumeration fails.
#[tauri::command]
#[specta::specta]
pub fn list_audio_devices(
    manager: State<'_, SharedSessionManager>,
) -> Result<AudioDevicesDto, AppError> {
    manager.list_audio_devices()
}

/// Starts pre-call dual-channel RMS audio meter testing without writing files or invoking STT.
///
/// # Errors
///
/// Returns [`AppError::SessionAlreadyActive`] or [`AppError::Audio`] on failure.
#[tauri::command]
#[specta::specta]
pub async fn start_audio_preview(
    manager: State<'_, SharedSessionManager>,
    input_device_id: Option<String>,
    output_device_id: Option<String>,
) -> Result<(), AppError> {
    manager
        .start_audio_preview(input_device_id, output_device_id)
        .await
}

/// Stops any active pre-call audio meter preview.
///
/// # Errors
///
/// Currently infallible; returns `Ok(())`.
#[tauri::command]
#[specta::specta]
pub async fn stop_audio_preview(manager: State<'_, SharedSessionManager>) -> Result<(), AppError> {
    manager.stop_audio_preview().await;
    Ok(())
}

/// Starts dual-channel audio capture, STT, and SQLite persistence for a new meeting.
///
/// # Errors
///
/// Propagates [`AppError`] if a session is already active or audio/STT startup fails.
#[tauri::command]
#[specta::specta]
pub async fn start_meeting(
    manager: State<'_, SharedSessionManager>,
    request: StartMeetingRequest,
) -> Result<SessionSnapshotDto, AppError> {
    manager.start_meeting(request).await
}

/// Pauses pushing audio to STT while keeping the SQLite session open.
///
/// # Errors
///
/// Returns [`AppError::InvalidState`] if not currently recording.
#[tauri::command]
#[specta::specta]
pub async fn pause_meeting(
    manager: State<'_, SharedSessionManager>,
) -> Result<SessionSnapshotDto, AppError> {
    manager.pause_meeting().await
}

/// Resumes a paused recording session.
///
/// # Errors
///
/// Returns [`AppError::InvalidState`] if not currently paused.
#[tauri::command]
#[specta::specta]
pub async fn resume_meeting(
    manager: State<'_, SharedSessionManager>,
) -> Result<SessionSnapshotDto, AppError> {
    manager.resume_meeting().await
}

/// Stops the active recording, flushes STT, generates 3-part summary, and queues webhooks.
///
/// # Errors
///
/// Propagates [`AppError`] if no session is active or finalization fails.
#[tauri::command]
#[specta::specta]
pub async fn stop_meeting(
    manager: State<'_, SharedSessionManager>,
) -> Result<MeetingDetailDto, AppError> {
    manager.stop_meeting().await
}

/// Switches spoken language mode (hot-switching live STT if a session is active).
///
/// # Errors
///
/// Propagates [`AppError::Stt`] if switching language models fails.
#[tauri::command]
#[specta::specta]
pub async fn switch_language(
    manager: State<'_, SharedSessionManager>,
    language: LanguageMode,
) -> Result<SessionSnapshotDto, AppError> {
    manager.switch_language(language).await
}

/// Summarizes and completes a meeting recovered from a prior crash.
///
/// # Errors
///
/// Propagates [`AppError`] if the meeting is missing or summarization fails.
#[tauri::command]
#[specta::specta]
pub async fn finalize_recovered_meeting(
    manager: State<'_, SharedSessionManager>,
    meeting_id: String,
) -> Result<MeetingDetailDto, AppError> {
    manager.finalize_recovered_meeting(&meeting_id).await
}

/// Toggles compact always-on-top floating mode for the live call window and updates snapshot state.
///
/// # Errors
///
/// Returns [`AppError::Internal`] if window resizing or always-on-top fails.
#[tauri::command]
#[specta::specta]
pub fn set_compact_mode(
    window: WebviewWindow,
    manager: State<'_, SharedSessionManager>,
    compact: bool,
) -> Result<SessionSnapshotDto, AppError> {
    window
        .set_always_on_top(compact)
        .map_err(|err| AppError::Internal(format!("set always_on_top failed: {err}")))?;
    let (min_size, target_size) = if compact {
        (
            Size::Logical(LogicalSize::new(360.0, 480.0)),
            Size::Logical(LogicalSize::new(420.0, 640.0)),
        )
    } else {
        (
            Size::Logical(LogicalSize::new(960.0, 640.0)),
            Size::Logical(LogicalSize::new(1280.0, 840.0)),
        )
    };
    window
        .set_min_size(Some(min_size))
        .map_err(|err| AppError::Internal(format!("set window min_size failed: {err}")))?;
    window
        .set_size(target_size)
        .map_err(|err| AppError::Internal(format!("set window size failed: {err}")))?;
    Ok(manager.set_compact_mode(compact))
}
