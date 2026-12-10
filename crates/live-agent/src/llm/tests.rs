use super::adapter::{adapter_for_provider, StreamAction};
use super::json_utils::strip_json_code_fence;
use super::sse::SseLineDecoder;
use super::types::LlmProviderKind;

#[test]
fn strip_json_code_fence_handles_ollama_fences_and_think_tags() {
    let plain = "{\"ok\":true}";
    assert_eq!(strip_json_code_fence(plain), plain);

    let fenced = "```json\n{\"ok\":true}\n```";
    assert_eq!(strip_json_code_fence(fenced), plain);

    let with_think = "<think>reasoning step</think>\n```\n{\"ok\":true}\n```";
    assert_eq!(strip_json_code_fence(with_think), plain);

    let with_prose = "Sure!\n```json\n{\"ok\":true}\n```\nDone.";
    assert_eq!(strip_json_code_fence(with_prose), plain);
}

#[test]
fn resolve_endpoint_url_normalizes_root_and_v1_paths() {
    let openai = adapter_for_provider(LlmProviderKind::OpenAiCompatible);
    let anthropic = adapter_for_provider(LlmProviderKind::AnthropicNative);

    let oa1 = openai
        .resolve_endpoint_url("http://localhost:11434")
        .expect("valid url");
    assert_eq!(oa1.as_str(), "http://localhost:11434/v1/chat/completions");

    let oa2 = openai
        .resolve_endpoint_url("http://localhost:11434/v1/")
        .expect("valid url");
    assert_eq!(oa2.as_str(), "http://localhost:11434/v1/chat/completions");

    let oa3 = openai
        .resolve_endpoint_url("https://generativelanguage.googleapis.com/v1beta/openai")
        .expect("valid url");
    assert_eq!(
        oa3.as_str(),
        "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions"
    );

    let ant = anthropic
        .resolve_endpoint_url("https://api.anthropic.com")
        .expect("valid url");
    assert_eq!(ant.as_str(), "https://api.anthropic.com/v1/messages");
}

#[test]
fn sse_decoder_preserves_split_utf8_across_chunks() {
    let mut decoder = SseLineDecoder::new();
    let openai = adapter_for_provider(LlmProviderKind::OpenAiCompatible);
    let part1 = b"data: {\"choices\":[{\"delta\":{\"content\":\"Ch\xC3";
    let part2 = b"\xA0o\"}}]}\n\n";

    let a1 = decoder.push_bytes(part1, openai, "").expect("part1 ok");
    assert!(a1.is_empty());

    let a2 = decoder.push_bytes(part2, openai, "").expect("part2 ok");
    assert_eq!(a2.len(), 1);
    match &a2[0] {
        StreamAction::Delta(text) => assert_eq!(text, "Chào"),
        StreamAction::Done => panic!("expected delta"),
    }
}

#[test]
fn openai_adapter_ignores_null_error_field_in_envelope_and_sse() {
    let openai = adapter_for_provider(LlmProviderKind::OpenAiCompatible);
    let envelope = serde_json::json!({
        "error": null,
        "choices": [{
            "message": { "content": "hello" }
        }]
    });
    let text = openai
        .extract_completion_text(&envelope, "")
        .expect("null error must not fail");
    assert_eq!(text, "hello");

    let sse = openai
        .parse_sse_event(
            None,
            r#"{"error":null,"choices":[{"delta":{"content":"hi"}}]}"#,
            "",
        )
        .expect("null error in sse must not fail");
    assert_eq!(sse, Some(StreamAction::Delta("hi".to_owned())));
}
