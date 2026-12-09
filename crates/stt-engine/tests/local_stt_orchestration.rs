use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use core_types::{LanguageMode, SpeakerChannel, TranscriptEvent, VietnameseLocalPipeline};
use stt_engine::{
    default_model_manifest, LocalAsrBackend, LocalSttProvider, ModelLicense, SttError,
    SttSessionConfig, TranscriptionProvider, VadSegment, VadSegmenter,
};
use tempfile::tempdir;

struct ScriptedVad {
    active: bool,
    buffer: Vec<f32>,
    ready: VecDeque<VadSegment>,
    cursor: u64,
    segment_start: u64,
}

impl ScriptedVad {
    fn new() -> Self {
        Self {
            active: false,
            buffer: Vec::new(),
            ready: VecDeque::new(),
            cursor: 0,
            segment_start: 0,
        }
    }
}

impl VadSegmenter for ScriptedVad {
    fn accept_waveform(&mut self, samples_16khz: &[f32]) {
        for &s in samples_16khz {
            if s.abs() > 0.05 {
                if !self.active {
                    self.active = true;
                    self.segment_start = self.cursor;
                }
                self.buffer.push(s);
            } else if self.active {
                self.active = false;
                let samples = std::mem::take(&mut self.buffer);
                self.ready.push_back(VadSegment {
                    samples_16khz: samples,
                    start_offset_samples: self.segment_start,
                });
            }
            self.cursor += 1;
        }
    }

    fn is_speech_active(&self) -> bool {
        self.active
    }

    fn pop_completed_segment(&mut self) -> Option<VadSegment> {
        self.ready.pop_front()
    }

    fn flush(&mut self) -> Option<VadSegment> {
        self.active = false;
        if self.buffer.is_empty() {
            None
        } else {
            Some(VadSegment {
                samples_16khz: std::mem::take(&mut self.buffer),
                start_offset_samples: self.segment_start,
            })
        }
    }
}

struct SpyAsrBackend {
    name: &'static str,
    calls: AtomicUsize,
    prefix: &'static str,
}

impl LocalAsrBackend for SpyAsrBackend {
    fn engine_name(&self) -> &'static str {
        self.name
    }

    fn transcribe(&self, samples_16khz: &[f32], lang: Option<&str>) -> Result<String, SttError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(format!(
            "{}:{}:{}",
            self.prefix,
            lang.unwrap_or("auto"),
            samples_16khz.len()
        ))
    }
}

async fn drain_events(
    mut rx: tokio::sync::mpsc::Receiver<TranscriptEvent>,
) -> Vec<TranscriptEvent> {
    let mut out = Vec::new();
    while let Some(ev) = rx.recv().await {
        out.push(ev);
    }
    out
}

#[test]
fn test_opt_in_non_commercial_pipeline_rejected_without_acknowledgment() {
    let dir = tempdir().expect("tempdir");
    let cfg = SttSessionConfig {
        language: LanguageMode::Vietnamese,
        vi_pipeline: VietnameseLocalPipeline::OptInNonCommercialZipformerMoonshine,
        models_dir: dir.path().to_path_buf(),
        non_commercial_license_accepted: false,
        partial_interval_ms: 500,
        max_speech_duration_secs: 30,
    };
    let err = LocalSttProvider::from_config(&cfg).unwrap_err();
    assert!(matches!(err, SttError::LicenseNotAccepted { .. }));
}

#[test]
fn test_missing_model_file_returns_typed_error() {
    let dir = tempdir().expect("tempdir");
    let cfg = SttSessionConfig {
        language: LanguageMode::Vietnamese,
        vi_pipeline: VietnameseLocalPipeline::MitMoonshineStreaming,
        models_dir: dir.path().to_path_buf(),
        non_commercial_license_accepted: false,
        partial_interval_ms: 500,
        max_speech_duration_secs: 30,
    };
    let err = LocalSttProvider::from_config(&cfg).unwrap_err();
    assert!(matches!(err, SttError::ModelFileMissing { .. }));
    assert!(default_model_manifest()
        .iter()
        .any(|m| m.id == "moonshine-streaming-tiny-vi" && m.license == ModelLicense::Mit));
}

#[tokio::test]
async fn test_local_stt_isolates_you_and_them_and_shares_single_backend_instance() {
    let dir = tempdir().expect("tempdir");
    let cfg = SttSessionConfig {
        language: LanguageMode::Vietnamese,
        vi_pipeline: VietnameseLocalPipeline::MitMoonshineStreaming,
        models_dir: dir.path().to_path_buf(),
        non_commercial_license_accepted: false,
        partial_interval_ms: 500,
        max_speech_duration_secs: 30,
    };
    let shared_backend = Arc::new(SpyAsrBackend {
        name: "moonshine-streaming-vi",
        calls: AtomicUsize::new(0),
        prefix: "vi",
    });
    let mut provider = LocalSttProvider::new_with_components(
        cfg.clone(),
        Box::new(ScriptedVad::new()),
        Box::new(ScriptedVad::new()),
        shared_backend.clone(),
        None,
    );
    let rx = provider.start("sess-1", cfg).await.expect("start");
    let you_speech = vec![0.2_f32; 1600];
    let them_speech = vec![0.3_f32; 3200];
    provider
        .push_audio(SpeakerChannel::You, 0, &you_speech)
        .await
        .expect("push you");
    provider
        .push_audio(SpeakerChannel::You, 100, &[0.0; 160])
        .await
        .expect("end you");
    provider
        .push_audio(SpeakerChannel::Them, 200, &them_speech)
        .await
        .expect("push them");
    provider
        .push_audio(SpeakerChannel::Them, 400, &[0.0; 160])
        .await
        .expect("end them");
    provider.stop().await.expect("stop");

    let events = drain_events(rx).await;
    let finals: Vec<_> = events.into_iter().filter(|e| e.is_final).collect();
    assert_eq!(finals.len(), 2);
    assert_eq!(finals[0].channel, SpeakerChannel::You);
    assert_eq!(finals[1].channel, SpeakerChannel::Them);
    assert_ne!(finals[0].segment_id, finals[1].segment_id);
    assert_eq!(shared_backend.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn test_local_stt_two_pass_replaces_partial_with_final_same_segment_id() {
    let dir = tempdir().expect("tempdir");
    let cfg = SttSessionConfig {
        language: LanguageMode::Vietnamese,
        vi_pipeline: VietnameseLocalPipeline::MitMoonshinePlusWhisperTurbo,
        models_dir: dir.path().to_path_buf(),
        non_commercial_license_accepted: false,
        partial_interval_ms: 200,
        max_speech_duration_secs: 30,
    };
    let pass1 = Arc::new(SpyAsrBackend {
        name: "moonshine-streaming-vi",
        calls: AtomicUsize::new(0),
        prefix: "p1",
    });
    let pass2 = Arc::new(SpyAsrBackend {
        name: "whisper-turbo",
        calls: AtomicUsize::new(0),
        prefix: "p2",
    });
    let mut provider = LocalSttProvider::new_with_components(
        cfg.clone(),
        Box::new(ScriptedVad::new()),
        Box::new(ScriptedVad::new()),
        pass1,
        Some(pass2),
    );
    let rx = provider.start("sess-2", cfg).await.expect("start");
    let speech_chunk = vec![0.2_f32; 4_800];
    provider
        .push_audio(SpeakerChannel::You, 0, &speech_chunk)
        .await
        .expect("partial");
    provider
        .push_audio(SpeakerChannel::You, 300, &speech_chunk)
        .await
        .expect("more");
    provider
        .push_audio(SpeakerChannel::You, 600, &[0.0; 160])
        .await
        .expect("end");
    provider.stop().await.expect("stop");

    let events = drain_events(rx).await;
    let partial = events.iter().find(|e| !e.is_final).expect("has partial");
    let final_ev = events.iter().find(|e| e.is_final).expect("has final");
    assert_eq!(partial.segment_id, final_ev.segment_id);
    assert!(partial.text.starts_with("p1:"));
    assert!(final_ev.text.starts_with("p2:"));
}

#[tokio::test]
async fn test_local_stt_force_flushes_utterance_at_30s_cap() {
    let dir = tempdir().expect("tempdir");
    let cfg = SttSessionConfig {
        language: LanguageMode::Vietnamese,
        vi_pipeline: VietnameseLocalPipeline::MitMoonshineStreaming,
        models_dir: dir.path().to_path_buf(),
        non_commercial_license_accepted: false,
        partial_interval_ms: 10_000,
        max_speech_duration_secs: 30,
    };
    let backend = Arc::new(SpyAsrBackend {
        name: "moonshine-streaming-vi",
        calls: AtomicUsize::new(0),
        prefix: "cap",
    });
    let mut provider = LocalSttProvider::new_with_components(
        cfg.clone(),
        Box::new(ScriptedVad::new()),
        Box::new(ScriptedVad::new()),
        backend,
        None,
    );
    let rx = provider.start("sess-3", cfg).await.expect("start");
    // 31 seconds of continuous speech without pauses (496_000 samples)
    let one_sec_speech = vec![0.25_f32; 16_000];
    for sec in 0..31u64 {
        provider
            .push_audio(SpeakerChannel::You, sec * 1000, &one_sec_speech)
            .await
            .expect("push");
    }
    provider.stop().await.expect("stop");

    let finals: Vec<_> = drain_events(rx)
        .await
        .into_iter()
        .filter(|e| e.is_final)
        .collect();
    assert_eq!(finals.len(), 2);
    assert!(finals[0].text.ends_with(":480000"));
    assert!(finals[1].text.ends_with(":16000"));
    assert_ne!(finals[0].segment_id, finals[1].segment_id);
}

#[tokio::test]
async fn test_local_stt_hot_language_switch_flushes_active_segment() {
    let dir = tempdir().expect("tempdir");
    let cfg = SttSessionConfig {
        language: LanguageMode::Vietnamese,
        vi_pipeline: VietnameseLocalPipeline::MitMoonshineStreaming,
        models_dir: dir.path().to_path_buf(),
        non_commercial_license_accepted: false,
        partial_interval_ms: 5_000,
        max_speech_duration_secs: 30,
    };
    let backend = Arc::new(SpyAsrBackend {
        name: "moonshine-streaming-vi",
        calls: AtomicUsize::new(0),
        prefix: "sw",
    });
    let mut provider = LocalSttProvider::new_with_components(
        cfg.clone(),
        Box::new(ScriptedVad::new()),
        Box::new(ScriptedVad::new()),
        backend,
        None,
    );
    let rx = provider.start("sess-4", cfg).await.expect("start");
    let vi_audio = vec![0.2_f32; 3_200];
    let en_audio = vec![0.2_f32; 1_600];
    provider
        .push_audio(SpeakerChannel::You, 0, &vi_audio)
        .await
        .expect("vi audio");
    provider
        .switch_language(LanguageMode::English)
        .await
        .expect("switch en");
    provider
        .push_audio(SpeakerChannel::You, 500, &en_audio)
        .await
        .expect("en audio");
    provider.stop().await.expect("stop");

    let finals: Vec<_> = drain_events(rx)
        .await
        .into_iter()
        .filter(|e| e.is_final)
        .collect();
    assert_eq!(finals.len(), 2);
    assert_eq!(finals[0].language, "vi");
    assert_eq!(finals[1].language, "en");
}

#[tokio::test]
async fn test_concurrent_same_channel_push_audio_preserves_event_ordering() {
    use std::sync::Mutex;

    struct DelayedBackend {
        call_index: AtomicUsize,
        order_log: Arc<Mutex<Vec<usize>>>,
    }

    impl LocalAsrBackend for DelayedBackend {
        fn engine_name(&self) -> &'static str {
            "delayed"
        }

        fn transcribe(&self, samples: &[f32], _: Option<&str>) -> Result<String, SttError> {
            let idx = self.call_index.fetch_add(1, Ordering::SeqCst);
            if idx == 0 {
                std::thread::sleep(std::time::Duration::from_millis(80));
            }
            self.order_log.lock().expect("order_log lock").push(idx);
            Ok(format!("utterance-{idx}-{}", samples.len()))
        }
    }

    let dir = tempdir().expect("tempdir");
    let cfg = SttSessionConfig {
        language: LanguageMode::Vietnamese,
        vi_pipeline: VietnameseLocalPipeline::MitMoonshineStreaming,
        models_dir: dir.path().to_path_buf(),
        non_commercial_license_accepted: false,
        partial_interval_ms: 5_000,
        max_speech_duration_secs: 30,
    };
    let order_log = Arc::new(Mutex::new(Vec::new()));
    let backend = Arc::new(DelayedBackend {
        call_index: AtomicUsize::new(0),
        order_log: Arc::clone(&order_log),
    });
    let mut provider = LocalSttProvider::new_with_components(
        cfg.clone(),
        Box::new(ScriptedVad::new()),
        Box::new(ScriptedVad::new()),
        backend,
        None,
    );
    let rx = provider.start("sess-order", cfg).await.expect("start");

    let mut seg1 = vec![0.2_f32; 1_600];
    seg1.extend(vec![0.0_f32; 160]);
    let mut seg2 = vec![0.3_f32; 3_200];
    seg2.extend(vec![0.0_f32; 160]);

    let p = &provider;
    let f1 = p.push_audio(SpeakerChannel::You, 0, &seg1);
    let f2 = async {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        p.push_audio(SpeakerChannel::You, 200, &seg2).await
    };
    let (r1, r2) = tokio::join!(f1, f2);
    r1.expect("push 1");
    r2.expect("push 2");
    provider.stop().await.expect("stop");

    let events = drain_events(rx).await;
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].text, "utterance-0-1600");
    assert_eq!(events[1].text, "utterance-1-3200");
    assert!(events[0].segment_id < events[1].segment_id);
}

#[tokio::test]
async fn test_switch_language_enforces_license_gate_before_flushing_active_speech() {
    let dir = tempdir().expect("tempdir");
    let cfg = SttSessionConfig {
        language: LanguageMode::English,
        vi_pipeline: VietnameseLocalPipeline::OptInNonCommercialZipformerMoonshine,
        models_dir: dir.path().to_path_buf(),
        non_commercial_license_accepted: true,
        partial_interval_ms: 5_000,
        max_speech_duration_secs: 30,
    };
    let backend = Arc::new(SpyAsrBackend {
        name: "whisper-small-en",
        calls: AtomicUsize::new(0),
        prefix: "en",
    });
    let mut provider = LocalSttProvider::new_with_components(
        cfg.clone(),
        Box::new(ScriptedVad::new()),
        Box::new(ScriptedVad::new()),
        backend.clone(),
        None,
    );
    let _rx = provider.start("sess-lic", cfg).await.expect("start");
    provider
        .push_audio(SpeakerChannel::You, 0, &vec![0.2_f32; 1_600])
        .await
        .expect("push active speech");

    // Revoke non-commercial acceptance via disallowed switch or check license rejection before flush:
    // Here we test switching pipeline or starting with unaccepted license does not flush or load.
    let err = provider
        .switch_vi_pipeline(
            VietnameseLocalPipeline::OptInNonCommercialZipformerMoonshine,
            false,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, SttError::LicenseNotAccepted { .. }));
    assert_eq!(
        backend.calls.load(Ordering::SeqCst),
        0,
        "must not flush or decode active speech when license gate rejects switch"
    );
}

#[test]
fn test_ffi_wrappers_reject_empty_model_files_before_sherpa_onnx() {
    let dir = tempdir().expect("tempdir");
    let empty_vad = dir.path().join("silero_vad.onnx");
    std::fs::write(&empty_vad, b"").expect("write empty vad");
    let err = stt_engine::SherpaSileroVad::new(&empty_vad, 30).unwrap_err();
    assert!(
        matches!(err, SttError::ModelFileEmpty { .. }),
        "expected ModelFileEmpty from SherpaSileroVad::new, got {err:?}"
    );

    let empty_enc = dir.path().join("encoder_model.onnx");
    let empty_dec = dir.path().join("decoder_model_merged.onnx");
    let empty_tok = dir.path().join("tokens.txt");
    std::fs::write(&empty_enc, b"").expect("write empty enc");
    std::fs::write(&empty_dec, b"nonempty").expect("write dec");
    std::fs::write(&empty_tok, b"nonempty").expect("write tok");

    let moon_err = stt_engine::SherpaMoonshineV2Backend::new(
        &empty_enc,
        &empty_dec,
        &empty_tok,
        "moonshine",
        1,
    )
    .unwrap_err();
    assert!(matches!(moon_err, SttError::ModelFileEmpty { .. }));

    let whisper_err =
        stt_engine::SherpaWhisperBackend::new(&empty_enc, &empty_dec, &empty_tok, "en", "whisp", 1)
            .unwrap_err();
    assert!(matches!(whisper_err, SttError::ModelFileEmpty { .. }));

    let zip_err = stt_engine::SherpaZipformerStreamingBackend::new(
        &empty_enc, &empty_dec, &empty_dec, &empty_tok, "zip", 1,
    )
    .unwrap_err();
    assert!(matches!(zip_err, SttError::ModelFileEmpty { .. }));

    // Interior NUL path must return typed InvalidModelPath instead of CString panic inside sherpa-onnx
    let nul_path = std::path::PathBuf::from("bad\0silero.onnx");
    let nul_err = stt_engine::SherpaSileroVad::new(&nul_path, 30).unwrap_err();
    assert!(matches!(nul_err, SttError::InvalidModelPath { .. }));
}
