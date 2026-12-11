//! Session state transitions: pre-call entry, recovery dismissal, pause, resume, language switch, stop, and recovery finalization.

use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use chrono::Utc;
use core_types::{LanguageMode, SessionState};

use crate::dto::{MeetingDetailDto, SessionSnapshotDto};
use crate::error::AppError;

use super::pipeline::flush_live_events;
use super::settings::persist_settings;
use super::SessionManager;

impl SessionManager {
    /// Transitions [`SessionState`] to [`SessionState::PreCallReady`] when no live call is active.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::InvalidState`] if a session is currently recording, paused, or finalizing.
    pub async fn enter_pre_call(&self) -> Result<SessionSnapshotDto, AppError> {
        let _gate = self.transition_gate.lock().await;
        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            match guard.state {
                SessionState::Idle
                | SessionState::PreCallReady
                | SessionState::Completed
                | SessionState::Recovered
                | SessionState::Error => {
                    guard.state = SessionState::PreCallReady;
                    guard.fallback_notice = None;
                }
                state => {
                    return Err(AppError::InvalidState {
                        from: state,
                        action: "enter_pre_call".to_owned(),
                    });
                }
            }
        }
        let snap = self.session_snapshot();
        self.emit_session_state(&snap, None);
        Ok(snap)
    }

    /// Dismisses the startup crash recovery banner and moves back to [`SessionState::Idle`].
    ///
    /// # Errors
    ///
    /// Returns [`AppError::InvalidState`] if a recording session is currently active.
    pub async fn dismiss_recovery(&self) -> Result<SessionSnapshotDto, AppError> {
        let _gate = self.transition_gate.lock().await;
        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if matches!(
                guard.state,
                SessionState::Recording | SessionState::Paused | SessionState::Finalizing
            ) {
                return Err(AppError::InvalidState {
                    from: guard.state,
                    action: "dismiss_recovery".to_owned(),
                });
            }
            guard.recovered_meetings.clear();
            if guard.state == SessionState::Recovered {
                guard.state = SessionState::Idle;
            }
        }
        let snap = self.session_snapshot();
        self.emit_session_state(&snap, None);
        Ok(snap)
    }

    /// Pauses audio forwarding to STT while keeping the SQLite meeting record open.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::InvalidState`] if the session is not currently [`SessionState::Recording`].
    pub async fn pause_meeting(&self) -> Result<SessionSnapshotDto, AppError> {
        let _gate = self.transition_gate.lock().await;
        let meeting_id = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.state != SessionState::Recording {
                return Err(AppError::InvalidState {
                    from: guard.state,
                    action: "pause_meeting".to_owned(),
                });
            }
            let active = guard.active.as_ref().ok_or(AppError::NoActiveSession)?;
            active.meeting_id.clone()
        };

        self.repo
            .update_meeting_status(&meeting_id, SessionState::Paused)
            .await?;

        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(active) = &guard.active {
                active.paused.store(true, Ordering::Release);
            }
            guard.state = SessionState::Paused;
        }
        let snap = self.session_snapshot();
        self.emit_session_state(&snap, None);
        Ok(snap)
    }

    /// Resumes a paused meeting session back to [`SessionState::Recording`].
    ///
    /// # Errors
    ///
    /// Returns [`AppError::InvalidState`] if the session is not currently [`SessionState::Paused`].
    pub async fn resume_meeting(&self) -> Result<SessionSnapshotDto, AppError> {
        let _gate = self.transition_gate.lock().await;
        let meeting_id = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.state != SessionState::Paused {
                return Err(AppError::InvalidState {
                    from: guard.state,
                    action: "resume_meeting".to_owned(),
                });
            }
            let active = guard.active.as_ref().ok_or(AppError::NoActiveSession)?;
            active.meeting_id.clone()
        };

        self.repo
            .update_meeting_status(&meeting_id, SessionState::Recording)
            .await?;

        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(active) = &guard.active {
                active.paused.store(false, Ordering::Release);
            }
            guard.state = SessionState::Recording;
        }
        let snap = self.session_snapshot();
        self.emit_session_state(&snap, None);
        Ok(snap)
    }

    /// Switches the spoken language profile (hot-switching an active STT session if recording).
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Stt`] if reloading language models fails.
    pub async fn switch_language(
        &self,
        language: LanguageMode,
    ) -> Result<SessionSnapshotDto, AppError> {
        let _gate = self.transition_gate.lock().await;
        let stt_opt = {
            let guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.active.as_ref().map(|a| Arc::clone(&a.stt_provider))
        };

        if let Some(stt_arc) = stt_opt {
            let mut stt = stt_arc.lock().await;
            stt.switch_language(language).await?;
        }

        {
            let mut s = self.settings.lock().unwrap_or_else(PoisonError::into_inner);
            s.language_mode = language;
        }
        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.language_mode = language;
        }
        let settings_copy = self
            .settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let _ = persist_settings(&self.paths, &settings_copy).await;

        let snap = self.session_snapshot();
        self.emit_session_state(&snap, None);
        Ok(snap)
    }

    /// Stops the active recording, flushes STT, runs 3-part summarization, and queues webhooks.
    ///
    /// # Errors
    ///
    /// Returns:
    /// - [`AppError::InvalidState`] if no session is `Recording` or `Paused`
    /// - [`AppError::Stt`] if flushing trailing STT fails
    /// - [`AppError::Storage`] if updating SQLite fails
    pub async fn stop_meeting(&self) -> Result<MeetingDetailDto, AppError> {
        let _gate = self.transition_gate.lock().await;
        let mut active = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if !matches!(guard.state, SessionState::Recording | SessionState::Paused) {
                return Err(AppError::InvalidState {
                    from: guard.state,
                    action: "stop_meeting".to_owned(),
                });
            }
            guard.state = SessionState::Finalizing;
            guard.active.take().ok_or(AppError::NoActiveSession)?
        };

        let mut first_err: Option<AppError> = self
            .repo
            .update_meeting_status(&active.meeting_id, SessionState::Finalizing)
            .await
            .err()
            .map(AppError::from);
        self.emit_session_state(&self.session_snapshot(), None);

        // Always tear down hardware capture, STT, and all 6 worker tasks unconditionally so
        // no handle or task can leak even when DB or STT returns an error.
        let _ = active.stop_tx.send(true);
        if let Some(capture) = active.capture.take() {
            let _ = tokio::task::spawn_blocking(move || capture.stop()).await;
        }
        if let Some(task) = active.audio_task.take() {
            let _ = task.await;
        }
        if let Some(task) = active.meter_task.take() {
            let _ = task.await;
        }
        if let Some(task) = active.metrics_task.take() {
            let _ = task.await;
        }

        let stt_stop_res = {
            let mut stt = active.stt_provider.lock().await;
            stt.stop().await
        };
        if let Err(err) = stt_stop_res {
            first_err.get_or_insert_with(|| AppError::from(err));
        }
        if let Some(task) = active.transcript_task.take() {
            let _ = task.await;
        }
        let _ = active.intel_stop_tx.send(true);
        if let Some(task) = active.intelligence_task.take() {
            let _ = task.await;
        }

        let metrics = active.orchestrator.metrics_snapshot();
        flush_live_events(&active.live_event_flush_tx).await;
        let meeting_id = active.meeting_id.clone();
        let started_at_ms = active.started_at_ms;
        let live_event_task = active.live_event_task.take();
        // Drop orchestrator & flush channel so live_event_task exits after draining all queued events.
        drop(active);
        if let Some(task) = live_event_task {
            let _ = task.await;
        }

        if let Some(err) = first_err {
            return Err(self.transition_to_error_state(metrics, err));
        }

        match self
            .finalize_stopped_meeting_db(&meeting_id, started_at_ms, &metrics)
            .await
        {
            Ok(summary_notice) => {
                {
                    let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
                    guard.state = SessionState::Completed;
                    guard.metrics = metrics;
                    guard.last_completed_meeting_id = Some(meeting_id.clone());
                    if summary_notice.is_some() {
                        guard.fallback_notice = summary_notice;
                    }
                }
                self.emit_session_state(&self.session_snapshot(), None);
                self.get_meeting_detail(&meeting_id).await
            }
            Err(err) => Err(self.transition_to_error_state(metrics, err)),
        }
    }

    async fn finalize_stopped_meeting_db(
        &self,
        meeting_id: &str,
        started_at_ms: i64,
        metrics: &core_types::MeetingMetrics,
    ) -> Result<Option<String>, AppError> {
        let ended_at = Utc::now().timestamp_millis();
        let duration_ms = u64::try_from(ended_at.saturating_sub(started_at_ms).max(0)).unwrap_or(0);

        self.repo
            .finalize_meeting(
                meeting_id,
                SessionState::Finalizing,
                ended_at,
                duration_ms,
                Some(metrics),
            )
            .await?;

        let summary_notice = self.try_summarize_and_save(meeting_id).await;

        self.repo
            .finalize_meeting(
                meeting_id,
                SessionState::Completed,
                ended_at,
                duration_ms,
                Some(metrics),
            )
            .await?;

        let detail_for_hooks = self.repo.get_meeting_detail(meeting_id).await?;
        let now_ms = Utc::now().timestamp_millis();
        let queued = self
            .repo
            .enqueue_webhooks_for_completed_meeting(&detail_for_hooks, now_ms)
            .await?;
        if !queued.is_empty() {
            let _ = self.webhook_dispatcher.dispatch_due_once(now_ms).await;
        }
        Ok(summary_notice)
    }

    fn transition_to_error_state(
        &self,
        metrics: core_types::MeetingMetrics,
        err: AppError,
    ) -> AppError {
        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.state = SessionState::Error;
            guard.metrics = metrics;
        }
        let snap = self.session_snapshot();
        self.emit_session_state(&snap, Some(err.to_string()));
        err
    }

    /// Summarizes and completes a meeting that was recovered after an unexpected crash.
    ///
    /// # Errors
    ///
    /// Returns [`AppError::Storage`] if the meeting is missing or DB update fails, or
    /// [`AppError::Agent`] if summarization fails on a non-empty transcript.
    pub async fn finalize_recovered_meeting(
        &self,
        meeting_id: &str,
    ) -> Result<MeetingDetailDto, AppError> {
        let _gate = self.transition_gate.lock().await;
        let detail = self.repo.get_meeting_detail(meeting_id).await?;
        if !detail.transcript.is_empty() {
            self.summarize_and_persist_strict(meeting_id).await?;
        }

        let ended_at = detail
            .meeting
            .ended_at
            .unwrap_or_else(|| Utc::now().timestamp_millis());
        let duration_ms = if detail.meeting.duration_ms > 0 {
            detail.meeting.duration_ms
        } else {
            detail
                .transcript
                .iter()
                .map(|s| s.end_ms)
                .max()
                .unwrap_or(0)
        };

        self.repo
            .finalize_meeting(
                meeting_id,
                SessionState::Completed,
                ended_at,
                duration_ms,
                detail.meeting.metrics.as_ref(),
            )
            .await?;

        {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.recovered_meetings.retain(|m| m.id != meeting_id);
            if guard.state == SessionState::Recovered && guard.recovered_meetings.is_empty() {
                guard.state = SessionState::Completed;
            }
            guard.last_completed_meeting_id = Some(meeting_id.to_owned());
        }
        self.emit_session_state(&self.session_snapshot(), None);
        self.get_meeting_detail(meeting_id).await
    }

    /// Cleanly tears down an active recording or paused session on desktop exit so the stereo WAV
    /// header is finalized on disk and trailing STT segments flush to SQLite while keeping the
    /// SQLite meeting row recoverable on the next launch (without blocking exit on remote LLM).
    pub(super) async fn teardown_active_for_shutdown(&self) {
        let active_opt = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.active.take()
        };
        let Some(mut active) = active_opt else {
            return;
        };

        let _ = active.stop_tx.send(true);
        let _ = active.intel_stop_tx.send(true);

        if let Some(capture) = active.capture.take() {
            let _ = tokio::time::timeout(
                Duration::from_secs(2),
                tokio::task::spawn_blocking(move || capture.stop()),
            )
            .await;
        }
        if let Some(task) = active.audio_task.take() {
            let _ = tokio::time::timeout(Duration::from_millis(500), task).await;
        }
        if let Some(task) = active.meter_task.take() {
            let _ = tokio::time::timeout(Duration::from_millis(250), task).await;
        }
        if let Some(task) = active.metrics_task.take() {
            let _ = tokio::time::timeout(Duration::from_millis(250), task).await;
        }

        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            let mut stt = active.stt_provider.lock().await;
            let _ = stt.stop().await;
        })
        .await;
        if let Some(task) = active.transcript_task.take() {
            let _ = tokio::time::timeout(Duration::from_secs(1), task).await;
        }
        if let Some(task) = active.intelligence_task.take() {
            task.abort();
        }
        let live_event_task = active.live_event_task.take();
        drop(active);
        if let Some(task) = live_event_task {
            let _ = tokio::time::timeout(Duration::from_millis(500), task).await;
        }
    }
}
