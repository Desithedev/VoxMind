use core_types::{
    ActionItem, AskAiTurnState, AudioDeviceInfo, AudioMeterReading, CloudSttProviderKind,
    CoachingCard, CoachingCardKind, KeyPointItem, LanguageMode, McpInvocationOrigin,
    McpInvocationRecord, McpInvocationStatus, McpToolProposal, MeetingMetrics, SessionState,
    SpeakerChannel, SttMode, SummaryDocument, TranscriptEvent, VietnameseLocalPipeline,
};

#[test]
fn test_transcript_event_and_enums_roundtrip_json() {
    let ev = TranscriptEvent {
        session_id: "sess-001".to_string(),
        segment_id: 42,
        channel: SpeakerChannel::You,
        text: "Xin chao anh".to_string(),
        is_final: true,
        start_ms: 1200,
        end_ms: 2450,
        language: "vi".to_string(),
        engine: "moonshine-streaming-vi".to_string(),
    };
    let json = serde_json::to_string(&ev).expect("serialize TranscriptEvent");
    let decoded: TranscriptEvent =
        serde_json::from_str(&json).expect("deserialize TranscriptEvent");
    assert_eq!(ev, decoded);

    let pipeline_json = serde_json::to_string(&VietnameseLocalPipeline::MitMoonshineStreaming)
        .expect("serialize pipeline");
    assert_eq!(pipeline_json, "\"mit_moonshine_streaming\"");

    let mode_json = serde_json::to_string(&SttMode::CloudWs).expect("serialize SttMode");
    assert_eq!(mode_json, "\"cloud_ws\"");

    let provider_json = serde_json::to_string(&CloudSttProviderKind::OpenAiRealtime)
        .expect("serialize CloudSttProviderKind");
    assert_eq!(provider_json, "\"open_ai_realtime\"");
}

#[test]
fn test_agent_and_summary_types_roundtrip_json() {
    let card = CoachingCard {
        id: "card-1".to_string(),
        kind: CoachingCardKind::SuggestedReply,
        title: "Goi y phan hoi gia".to_string(),
        content: "Theo CRM, khach dang dung goi Pro".to_string(),
        source_mcp_invocation_ids: vec!["mcp-9".to_string()],
        created_at_ms: 55_000,
        triggered_by_segment_id: Some(12),
    };
    let card_rt: CoachingCard =
        serde_json::from_str(&serde_json::to_string(&card).expect("ser")).expect("de");
    assert_eq!(card, card_rt);

    let ask_state = AskAiTurnState::AwaitingToolApproval {
        ask_id: "ask-1".to_string(),
        pending_proposal_id: "prop-3".to_string(),
    };
    let ask_json = serde_json::to_string(&ask_state).expect("ser ask_state");
    assert!(ask_json.contains("\"state\":\"awaiting_tool_approval\""));
    let ask_rt: AskAiTurnState = serde_json::from_str(&ask_json).expect("de");
    assert_eq!(ask_state, ask_rt);

    let summary = SummaryDocument {
        narrative_overview: "Cuoc goi trao doi gia han hop dong.".to_string(),
        key_points: vec![KeyPointItem {
            timestamp_ms: 10_000,
            text: "Khach can ho tro API webhook".to_string(),
        }],
        action_items: vec![ActionItem {
            owner: SpeakerChannel::You,
            description: "Gui tai lieu tich hop".to_string(),
            due_date: Some("2026-12-12".to_string()),
            priority: "high".to_string(),
        }],
    };
    let sum_rt: SummaryDocument =
        serde_json::from_str(&serde_json::to_string(&summary).expect("ser")).expect("de");
    assert_eq!(summary, sum_rt);
    let _ = (
        AudioDeviceInfo {
            id: "dev-1".to_string(),
            name: "Mic".to_string(),
            is_default: true,
            sample_rate: 48_000,
            channels: 1,
        },
        AudioMeterReading {
            channel: SpeakerChannel::Them,
            rms: 0.1,
            peak: 0.3,
            timestamp_ms: 100,
        },
        LanguageMode::Bilingual,
        SessionState::Recording,
        MeetingMetrics::default(),
        McpInvocationOrigin::AskAi,
        McpInvocationStatus::Proposed,
        McpToolProposal {
            id: "p1".to_string(),
            origin: McpInvocationOrigin::AutoLive,
            parent_ask_id: None,
            server_id: "crm".to_string(),
            tool_name: "update_deal".to_string(),
            arguments_json: "{}".to_string(),
            reason: "Update stage".to_string(),
            created_at_ms: 1000,
        },
        McpInvocationRecord {
            id: "r1".to_string(),
            origin: McpInvocationOrigin::PreCall,
            parent_ask_id: None,
            server_id: "crm".to_string(),
            tool_name: "get_account".to_string(),
            arguments_json: "{}".to_string(),
            status: McpInvocationStatus::Completed,
            result_summary: Some("OK".to_string()),
            raw_result_json: None,
            duration_ms: 120,
            created_at_ms: 2000,
        },
    );
}

#[test]
fn test_remaining_audio_session_and_mcp_types_roundtrip_json() {
    let device = AudioDeviceInfo {
        id: "dev-1".to_string(),
        name: "Mic".to_string(),
        is_default: true,
        sample_rate: 48_000,
        channels: 1,
    };
    let device_rt: AudioDeviceInfo =
        serde_json::from_str(&serde_json::to_string(&device).expect("ser")).expect("de");
    assert_eq!(device, device_rt);

    let meter = AudioMeterReading {
        channel: SpeakerChannel::Them,
        rms: 0.1,
        peak: 0.3,
        timestamp_ms: 100,
    };
    let meter_rt: AudioMeterReading =
        serde_json::from_str(&serde_json::to_string(&meter).expect("ser")).expect("de");
    assert_eq!(meter, meter_rt);

    let metrics = MeetingMetrics {
        you_talk_ms: 12_000,
        them_talk_ms: 18_000,
        you_ratio: 0.4,
        you_wpm: 135,
        them_wpm: 150,
        overlap_count: 2,
        monologue_alert_active: false,
        current_monologue_secs: 15,
    };
    let metrics_rt: MeetingMetrics =
        serde_json::from_str(&serde_json::to_string(&metrics).expect("ser")).expect("de");
    assert_eq!(metrics, metrics_rt);

    let session_json = serde_json::to_string(&SessionState::PreCallReady).expect("ser");
    assert_eq!(session_json, "\"pre_call_ready\"");
    assert_eq!(
        serde_json::from_str::<SessionState>(&session_json).expect("de"),
        SessionState::PreCallReady
    );

    let proposal = McpToolProposal {
        id: "p1".to_string(),
        origin: McpInvocationOrigin::AutoLive,
        parent_ask_id: Some("ask-7".to_string()),
        server_id: "crm".to_string(),
        tool_name: "update_deal".to_string(),
        arguments_json: "{\"stage\":\"qualified\"}".to_string(),
        reason: "Update stage".to_string(),
        created_at_ms: 1000,
    };
    let proposal_rt: McpToolProposal =
        serde_json::from_str(&serde_json::to_string(&proposal).expect("ser")).expect("de");
    assert_eq!(proposal, proposal_rt);

    let record = McpInvocationRecord {
        id: "r1".to_string(),
        origin: McpInvocationOrigin::AskAi,
        parent_ask_id: Some("ask-7".to_string()),
        server_id: "crm".to_string(),
        tool_name: "get_account".to_string(),
        arguments_json: "{}".to_string(),
        status: McpInvocationStatus::ApprovedRunning,
        result_summary: Some("OK".to_string()),
        raw_result_json: Some("{\"ok\":true}".to_string()),
        duration_ms: 120,
        created_at_ms: 2000,
    };
    let record_rt: McpInvocationRecord =
        serde_json::from_str(&serde_json::to_string(&record).expect("ser")).expect("de");
    assert_eq!(record, record_rt);

    for (state, expected_json) in [
        (AskAiTurnState::Streaming, "{\"state\":\"streaming\"}"),
        (AskAiTurnState::Completed, "{\"state\":\"completed\"}"),
        (AskAiTurnState::Failed, "{\"state\":\"failed\"}"),
    ] {
        let json = serde_json::to_string(&state).expect("ser");
        assert_eq!(json, expected_json);
        let decoded: AskAiTurnState = serde_json::from_str(&json).expect("de");
        assert_eq!(state, decoded);
    }
}
