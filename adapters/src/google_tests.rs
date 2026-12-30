//! Tests for `google`.
#![cfg(test)]

use super::*;

/// Regression for #619: after the loop-level scrub runs, an assistant
/// message that originally carried `arguments: Null` with `partial_json`
/// set must serialize with `args: {}` so the Gemini API accepts the
/// replayed history on the next turn.
#[test]
fn convert_messages_sanitized_tool_use_becomes_empty_object_args() {
    let mut assistant = HarnessAssistantMessage::new(
        vec![ContentBlock::ToolCall {
            id: "call_1".into(),
            name: "read_file".into(),
            arguments: Value::Null,
            partial_json: Some(r#"{"path": "/tm"#.into()),
        }],
        "google",
        "gemini-2.0-flash",
    )
    .with_stop_reason(StopReason::Length)
    .with_timestamp(0);

    swink_agent::sanitize_incomplete_tool_calls(&mut assistant);

    let messages = vec![AgentMessage::Llm(LlmMessage::Assistant(assistant))];
    let converted = convert_messages(&messages, "google");

    assert_eq!(converted.len(), 1);
    assert_eq!(converted[0].role, "model");
    let json = serde_json::to_value(&converted[0]).unwrap();
    let part = &json["parts"][0];
    let args = &part["functionCall"]["args"];
    assert!(
        args.is_object(),
        "functionCall.args must be a JSON object, got {args:?}"
    );
    assert_eq!(args.as_object().unwrap().len(), 0);
}

#[test]
fn terminal_parse_error_flushes_final_tool_delta_before_generic_error() {
    let mut state = GeminiStreamState::default();
    let (content_index, _) = state
        .blocks
        .open_tool_call("call_1".into(), "read_file".into());
    state.tool_calls.insert(
        "provider:call_1".into(),
        GeminiToolCallState {
            content_index,
            name: "read_file".into(),
            arguments: r#"{"path":"foo.rs"}"#.into(),
        },
    );

    let events = state.emit_terminal_error(
        AssistantMessageEvent::error("Google JSON parse error: bad payload"),
        true,
    );
    let delta_index = events
        .iter()
        .position(|event| matches!(event, AssistantMessageEvent::ToolCallDelta { .. }))
        .expect("final tool delta");
    let end_index = events
        .iter()
        .position(|event| matches!(event, AssistantMessageEvent::ToolCallEnd { .. }))
        .expect("tool call end");
    let error_index = events
        .iter()
        .position(|event| matches!(event, AssistantMessageEvent::Error { .. }))
        .expect("terminal error");

    assert!(
        delta_index < end_index && end_index < error_index,
        "pending tool-call state must flush before the terminal error: {events:?}"
    );
    match &events[error_index] {
        AssistantMessageEvent::Error { error_kind, .. } => {
            assert!(
                error_kind.is_none(),
                "JSON parse errors must be non-retryable protocol errors"
            );
        }
        event => panic!("expected terminal error, got {event:?}"),
    }
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, AssistantMessageEvent::Done { .. })),
        "terminal error path must not emit Done"
    );
}

#[tokio::test]
async fn pre_cancelled_stream_aborts_before_request_send() {
    let gemini = GeminiStreamFn::new("http://127.0.0.1:1", "api-key", ApiVersion::V1beta);
    let model = ModelSpec::new("google", "gemini-2.0-flash");
    let context = AgentContext::new(String::new(), vec![], vec![]);
    let options = StreamOptions::default();
    let token = CancellationToken::new();
    token.cancel();

    let events: Vec<_> = gemini
        .stream(&model, &context, &options, token)
        .collect()
        .await;

    assert_eq!(events.len(), 2, "expected Start + Error: {events:?}");
    assert!(matches!(events[0], AssistantMessageEvent::Start));
    match &events[1] {
        AssistantMessageEvent::Error {
            stop_reason,
            error_message,
            ..
        } => {
            assert_eq!(*stop_reason, StopReason::Aborted);
            assert!(
                error_message.contains("cancelled"),
                "unexpected cancellation message: {error_message}"
            );
        }
        other => panic!("expected aborted terminal event, got {other:?}"),
    }
}

#[test]
fn the_served_model_is_reported_once() {
    let mut state = GeminiStreamState::default();
    let mut events = Vec::new();

    for _ in 0..2 {
        let chunk = serde_json::from_str(r#"{"modelVersion":"gemini-served"}"#).unwrap();
        process_chunk(chunk, &mut state, &mut events);
    }

    assert!(matches!(
        events.as_slice(),
        [AssistantMessageEvent::ModelServed { model_id }] if model_id == "gemini-served"
    ));
}

#[test]
fn a_thinking_signature_goes_back_only_to_its_own_provider() {
    for (provider, signature) in [("google", Some("sig")), ("anthropic", None)] {
        let message = HarnessAssistantMessage::new(
            vec![ContentBlock::Thinking {
                thinking: "hmm".into(),
                signature: Some("sig".into()),
            }],
            provider,
            "model",
        );
        let messages = [AgentMessage::Llm(LlmMessage::Assistant(message))];
        let converted = convert_messages(&messages, "google");
        assert_eq!(
            converted[0].parts[0].thought_signature.as_deref(),
            signature
        );
    }
}

fn usage_after(chunk: &str) -> Usage {
    let mut state = GeminiStreamState::default();
    let mut events = Vec::new();
    process_chunk(
        serde_json::from_str(chunk).unwrap(),
        &mut state,
        &mut events,
    );
    state.usage
}

#[test]
fn cached_tokens_are_reported_and_taken_out_of_input() {
    let usage = usage_after(
        r#"{"usageMetadata":{"promptTokenCount":1000,"cachedContentTokenCount":600,"candidatesTokenCount":50,"totalTokenCount":1050}}"#,
    );

    assert_eq!(usage.input, 400);
    assert_eq!(usage.cache_read, 600);
    assert_eq!(usage.output, 50);
    assert_eq!(usage.total, 1050);
}

#[test]
fn usage_without_a_cached_count_is_unchanged() {
    let usage = usage_after(
        r#"{"usageMetadata":{"promptTokenCount":1000,"candidatesTokenCount":50,"totalTokenCount":1050}}"#,
    );

    assert_eq!(usage.input, 1000);
    assert_eq!(usage.cache_read, 0);
    assert_eq!(usage.total, 1050);
}

#[test]
fn a_cached_count_above_the_prompt_count_does_not_underflow() {
    let usage = usage_after(
        r#"{"usageMetadata":{"promptTokenCount":100,"cachedContentTokenCount":600,"candidatesTokenCount":5,"totalTokenCount":105}}"#,
    );

    assert_eq!(usage.input, 0);
    assert_eq!(usage.cache_read, 100);
}

fn adjacency_roles(entries: &serde_json::Value, role_key: &str) -> Vec<String> {
    entries
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry[role_key].as_str().unwrap_or("-").to_owned())
        .collect()
}

#[test]
fn a_user_text_message_next_to_any_message_stays_its_own_user_content() {
    let expected = [
        ("after_tool_result", &["user", "model", "user", "user"][..]),
        ("after_user", &["user", "user"][..]),
        ("after_assistant", &["user", "model", "user"][..]),
        ("before_user", &["user", "user"][..]),
    ];
    for ((name, messages), (expected_name, roles)) in
        swink_agent::testing::adjacent_user_message_cases()
            .into_iter()
            .zip(expected)
    {
        assert_eq!(name, expected_name);
        let converted = serde_json::to_value(convert_messages(&messages, "google")).unwrap();
        assert_eq!(adjacency_roles(&converted, "role"), roles, "{name}");
        assert_eq!(
            converted.to_string().matches("dynamic").count(),
            1,
            "{name}"
        );
    }
}

#[test]
fn the_cache_strategy_and_lifetime_do_not_change_the_request() {
    let context = AgentContext::new(
        "Be terse.",
        swink_agent::testing::adjacent_user_message_cases()
            .remove(0)
            .1,
        Vec::new(),
    );
    let plain = serde_json::to_value(convert_request(
        "google",
        &context,
        &StreamOptions::default(),
    ))
    .unwrap();
    let cached = serde_json::to_value(convert_request(
        "google",
        &context,
        &StreamOptions::default()
            .with_cache_strategy(swink_agent::CacheStrategy::Auto)
            .with_cache_lifetime(swink_agent::CacheLifetime::Extended),
    ))
    .unwrap();

    assert_eq!(plain, cached);
}
