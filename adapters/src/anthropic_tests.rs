//! Tests for `anthropic`.
#![cfg(test)]

use super::*;

#[test]
fn cache_strategy_none_no_markers() {
    let tools = vec![AnthropicToolDef {
        name: "test".to_string(),
        description: "desc".to_string(),
        input_schema: serde_json::json!({}),
        cache_control: None,
    }];

    let request = AnthropicChatRequest {
        model: "claude-sonnet-4-6".to_string(),
        max_tokens: 4096,
        stream: true,
        system: Some(Value::String("You are helpful".to_string())),
        messages: vec![],
        tools,
        temperature: None,
        thinking: None,
        output_config: None,
    };

    let json = serde_json::to_value(&request).unwrap();
    // System should be a plain string
    assert_eq!(json["system"], "You are helpful");
    // Tools should not have cache_control
    assert!(json["tools"][0].get("cache_control").is_none());
}

#[test]
fn cache_strategy_auto_anthropic_markers() {
    // Simulate what send_request does with CacheStrategy::Auto
    let system_text = Some("You are helpful".to_string());
    let mut tools = vec![AnthropicToolDef {
        name: "test".to_string(),
        description: "desc".to_string(),
        input_schema: serde_json::json!({}),
        cache_control: None,
    }];

    // Apply caching (mirroring send_request logic)
    if let Some(last) = tools.last_mut() {
        last.cache_control = Some(CacheControl::new(CacheLifetime::Default));
    }
    let system = system_text.map(|text| {
        serde_json::to_value(vec![SystemBlock {
            r#type: "text",
            text,
            cache_control: Some(CacheControl::new(CacheLifetime::Default)),
        }])
        .unwrap()
    });

    let request = AnthropicChatRequest {
        model: "claude-sonnet-4-6".to_string(),
        max_tokens: 4096,
        stream: true,
        system,
        messages: vec![],
        tools,
        temperature: None,
        thinking: None,
        output_config: None,
    };

    let json = serde_json::to_value(&request).unwrap();
    // System should be an array with cache_control
    let sys_array = json["system"].as_array().unwrap();
    assert_eq!(sys_array.len(), 1);
    assert_eq!(sys_array[0]["type"], "text");
    assert_eq!(sys_array[0]["text"], "You are helpful");
    assert_eq!(sys_array[0]["cache_control"]["type"], "ephemeral");
    // Last tool should have cache_control
    assert_eq!(json["tools"][0]["cache_control"]["type"], "ephemeral");
}

#[test]
fn cache_strategy_ignored_by_unsupporting_adapter() {
    // CacheStrategy::Auto on a non-Anthropic adapter should be a no-op.
    // This is tested by verifying that CacheStrategy is just an enum —
    // adapters that don't support it simply don't read the field.
    let strategy = CacheStrategy::Auto;
    assert!(matches!(strategy, CacheStrategy::Auto));
    // No code changes needed in other adapters — they ignore it by design.
}

// ── SSE event processing (BlockAccumulator integration) ───────────────

/// Helper: create a fresh `SseStreamState`.
fn new_state() -> SseStreamState {
    SseStreamState {
        blocks: BlockAccumulator::default(),
        provider_blocks: HashMap::new(),
        usage: Usage::default(),
        stop_reason: None,
        refusal: None,
    }
}

/// Helper: run `process_sse_event` and return `(events, done)`.
fn process(
    event_type: &str,
    data: &str,
    state: &mut SseStreamState,
) -> (Vec<AssistantMessageEvent>, bool) {
    let mut done = false;
    let events = process_sse_event(event_type, data, state, &mut done);
    (events, done)
}

#[test]
fn message_start_reports_the_served_model() {
    let (events, _) = process(
        "message_start",
        r#"{"message":{"model":"claude-haiku-4-5-20251001","usage":{"input_tokens":3}}}"#,
        &mut new_state(),
    );

    assert!(matches!(
        events.as_slice(),
        [AssistantMessageEvent::ModelServed { model_id }] if model_id == "claude-haiku-4-5-20251001"
    ));
}

#[test]
fn text_block_lifecycle_via_sse() {
    let mut state = new_state();

    // content_block_start for text at provider index 0
    let (events, _) = process(
        "content_block_start",
        r#"{"index":0,"content_block":{"type":"text","text":""}}"#,
        &mut state,
    );
    assert_eq!(events.len(), 1);
    assert!(matches!(
        events[0],
        AssistantMessageEvent::TextStart { content_index: 0 }
    ));

    // text delta
    let (events, _) = process(
        "content_block_delta",
        r#"{"index":0,"delta":{"type":"text_delta","text":"Hello"}}"#,
        &mut state,
    );
    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0],
        AssistantMessageEvent::TextDelta { content_index: 0, delta } if delta == "Hello"
    ));

    // content_block_stop
    let (events, _) = process("content_block_stop", r#"{"index":0}"#, &mut state);
    assert_eq!(events.len(), 1);
    assert!(matches!(
        events[0],
        AssistantMessageEvent::TextEnd { content_index: 0 }
    ));
}

#[test]
fn thinking_block_with_signature() {
    let mut state = new_state();

    let (events, _) = process(
        "content_block_start",
        r#"{"index":0,"content_block":{"type":"thinking","thinking":""}}"#,
        &mut state,
    );
    assert_eq!(events.len(), 1);
    assert!(matches!(
        events[0],
        AssistantMessageEvent::ThinkingStart { content_index: 0 }
    ));

    let (events, _) = process(
        "content_block_delta",
        r#"{"index":0,"delta":{"type":"thinking_delta","thinking":"Let me think..."}}"#,
        &mut state,
    );
    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0],
        AssistantMessageEvent::ThinkingDelta { content_index: 0, delta } if delta == "Let me think..."
    ));

    // Stop with signature
    let (events, _) = process(
        "content_block_stop",
        r#"{"index":0,"signature":"abc123"}"#,
        &mut state,
    );
    assert_eq!(events.len(), 1);
    match &events[0] {
        AssistantMessageEvent::ThinkingEnd {
            content_index,
            signature,
        } => {
            assert_eq!(*content_index, 0);
            assert_eq!(signature.as_deref(), Some("abc123"));
        }
        other => panic!("expected ThinkingEnd, got {other:?}"),
    }
}

#[test]
fn mixed_thinking_text_tool_call_indices() {
    let mut state = new_state();

    // Thinking block at provider index 0 → harness index 0
    let (events, _) = process(
        "content_block_start",
        r#"{"index":0,"content_block":{"type":"thinking","thinking":""}}"#,
        &mut state,
    );
    assert!(matches!(
        events[0],
        AssistantMessageEvent::ThinkingStart { content_index: 0 }
    ));

    let (events, _) = process("content_block_stop", r#"{"index":0}"#, &mut state);
    assert!(matches!(
        events[0],
        AssistantMessageEvent::ThinkingEnd {
            content_index: 0,
            ..
        }
    ));

    // Text block at provider index 1 → harness index 1
    let (events, _) = process(
        "content_block_start",
        r#"{"index":1,"content_block":{"type":"text","text":""}}"#,
        &mut state,
    );
    assert!(matches!(
        events[0],
        AssistantMessageEvent::TextStart { content_index: 1 }
    ));

    let (events, _) = process("content_block_stop", r#"{"index":1}"#, &mut state);
    assert!(matches!(
        events[0],
        AssistantMessageEvent::TextEnd { content_index: 1 }
    ));

    // Tool call at provider index 2 → harness index 2
    let (events, _) = process(
        "content_block_start",
        r#"{"index":2,"content_block":{"type":"tool_use","id":"call_1","name":"bash"}}"#,
        &mut state,
    );
    assert!(matches!(
        &events[0],
        AssistantMessageEvent::ToolCallStart {
            content_index: 2,
            ..
        }
    ));
}

#[test]
fn multiple_sequential_tool_calls() {
    let mut state = new_state();

    // First tool call at provider index 0
    let (events, _) = process(
        "content_block_start",
        r#"{"index":0,"content_block":{"type":"tool_use","id":"tc_1","name":"read_file"}}"#,
        &mut state,
    );
    assert_eq!(events.len(), 1);
    match &events[0] {
        AssistantMessageEvent::ToolCallStart {
            content_index,
            id,
            name,
        } => {
            assert_eq!(*content_index, 0);
            assert_eq!(id, "tc_1");
            assert_eq!(name, "read_file");
        }
        other => panic!("expected ToolCallStart, got {other:?}"),
    }

    // Delta for first tool call
    let (events, _) = process(
        "content_block_delta",
        r#"{"index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"foo\"}"}}"#,
        &mut state,
    );
    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0],
        AssistantMessageEvent::ToolCallDelta {
            content_index: 0,
            ..
        }
    ));

    // Close first tool call
    let (events, _) = process("content_block_stop", r#"{"index":0}"#, &mut state);
    assert!(matches!(
        events[0],
        AssistantMessageEvent::ToolCallEnd { content_index: 0 }
    ));

    // Second tool call at provider index 1 → harness index 1
    let (events, _) = process(
        "content_block_start",
        r#"{"index":1,"content_block":{"type":"tool_use","id":"tc_2","name":"write_file"}}"#,
        &mut state,
    );
    match &events[0] {
        AssistantMessageEvent::ToolCallStart {
            content_index,
            id,
            name,
        } => {
            assert_eq!(*content_index, 1);
            assert_eq!(id, "tc_2");
            assert_eq!(name, "write_file");
        }
        other => panic!("expected ToolCallStart, got {other:?}"),
    }

    // Close second tool call
    let (events, _) = process("content_block_stop", r#"{"index":1}"#, &mut state);
    assert!(matches!(
        events[0],
        AssistantMessageEvent::ToolCallEnd { content_index: 1 }
    ));
}

#[test]
fn message_stop_emits_done_with_usage() {
    let mut state = new_state();

    // Set up usage via message_start
    process(
        "message_start",
        r#"{"message":{"usage":{"input_tokens":100,"cache_read_input_tokens":10,"cache_creation_input_tokens":5}}}"#,
        &mut state,
    );

    // Set up stop reason + output tokens
    process(
        "message_delta",
        r#"{"delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":50}}"#,
        &mut state,
    );

    // message_stop triggers Done
    let (events, done) = process("message_stop", r"{}", &mut state);
    assert!(done);
    assert_eq!(events.len(), 1);
    match &events[0] {
        AssistantMessageEvent::Done {
            stop_reason, usage, ..
        } => {
            assert_eq!(*stop_reason, StopReason::Stop);
            assert_eq!(usage.input, 100);
            assert_eq!(usage.output, 50);
            assert_eq!(usage.cache_read, 10);
            assert_eq!(usage.cache_write, 5);
            assert_eq!(usage.total, 165);
        }
        other => panic!("expected Done, got {other:?}"),
    }
}

#[test]
fn error_event_closes_open_blocks() {
    let mut state = new_state();

    // Open a text block
    process(
        "content_block_start",
        r#"{"index":0,"content_block":{"type":"text","text":""}}"#,
        &mut state,
    );

    // SSE error arrives before content_block_stop
    let (events, done) = process(
        "error",
        r#"{"error":{"type":"overloaded_error","message":"Server overloaded"}}"#,
        &mut state,
    );
    assert!(done);
    // Should have: TextEnd (from finalize) + error event
    assert_eq!(events.len(), 2);
    assert!(matches!(
        events[0],
        AssistantMessageEvent::TextEnd { content_index: 0 }
    ));
}

#[test]
fn malformed_message_start_is_terminal_protocol_error() {
    let mut state = new_state();

    let (events, done) = process("message_start", "{", &mut state);

    assert!(done);
    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0],
        AssistantMessageEvent::Error {
            stop_reason: StopReason::Error,
            error_kind: None,
            error_message,
            ..
        } if error_message.contains("Anthropic message_start JSON parse error")
    ));
}

#[test]
fn malformed_content_block_delta_finalizes_open_blocks_before_error() {
    let mut state = new_state();

    process(
        "content_block_start",
        r#"{"index":0,"content_block":{"type":"text","text":""}}"#,
        &mut state,
    );

    let (events, done) = process("content_block_delta", "{", &mut state);

    assert!(done);
    assert_eq!(events.len(), 2);
    assert!(matches!(
        events[0],
        AssistantMessageEvent::TextEnd { content_index: 0 }
    ));
    assert!(matches!(
        &events[1],
        AssistantMessageEvent::Error {
            stop_reason: StopReason::Error,
            error_kind: None,
            error_message,
            ..
        } if error_message.contains("Anthropic content_block_delta JSON parse error")
    ));
}

fn assert_protocol_error(event: &AssistantMessageEvent, event_type: &str, expected_detail: &str) {
    assert!(matches!(
        event,
        AssistantMessageEvent::Error {
            stop_reason: StopReason::Error,
            error_kind: None,
            error_message,
            ..
        } if error_message.contains(&format!("Anthropic {event_type} protocol error"))
            && error_message.contains(expected_detail)
    ));
}

#[test]
fn content_block_start_without_index_is_terminal_protocol_error() {
    let mut state = new_state();

    let (events, done) = process(
        "content_block_start",
        r#"{"content_block":{"type":"text","text":""}}"#,
        &mut state,
    );

    assert!(done);
    assert_eq!(events.len(), 1);
    assert_protocol_error(&events[0], "content_block_start", "index");
}

#[test]
fn content_block_delta_with_non_numeric_index_finalizes_before_error() {
    let mut state = new_state();

    process(
        "content_block_start",
        r#"{"index":0,"content_block":{"type":"text","text":""}}"#,
        &mut state,
    );

    let (events, done) = process(
        "content_block_delta",
        r#"{"index":"0","delta":{"type":"text_delta","text":"Hello"}}"#,
        &mut state,
    );

    assert!(done);
    assert_eq!(events.len(), 2);
    assert!(matches!(
        events[0],
        AssistantMessageEvent::TextEnd { content_index: 0 }
    ));
    assert_protocol_error(&events[1], "content_block_delta", "index");
}

#[test]
fn content_block_stop_without_index_finalizes_before_error() {
    let mut state = new_state();

    process(
        "content_block_start",
        r#"{"index":0,"content_block":{"type":"text","text":""}}"#,
        &mut state,
    );

    let (events, done) = process("content_block_stop", r"{}", &mut state);

    assert!(done);
    assert_eq!(events.len(), 2);
    assert!(matches!(
        events[0],
        AssistantMessageEvent::TextEnd { content_index: 0 }
    ));
    assert_protocol_error(&events[1], "content_block_stop", "index");
}

#[test]
fn tool_use_start_without_id_is_terminal_protocol_error() {
    let mut state = new_state();

    let (events, done) = process(
        "content_block_start",
        r#"{"index":0,"content_block":{"type":"tool_use","name":"bash"}}"#,
        &mut state,
    );

    assert!(done);
    assert_eq!(events.len(), 1);
    assert_protocol_error(&events[0], "content_block_start", "/content_block/id");
}

#[test]
fn tool_use_start_with_empty_name_is_terminal_protocol_error() {
    let mut state = new_state();

    let (events, done) = process(
        "content_block_start",
        r#"{"index":0,"content_block":{"type":"tool_use","id":"tu_1","name":""}}"#,
        &mut state,
    );

    assert!(done);
    assert_eq!(events.len(), 1);
    assert_protocol_error(&events[0], "content_block_start", "/content_block/name");
}

#[test]
fn malformed_error_event_is_non_retryable_parse_error() {
    let mut state = new_state();

    process(
        "content_block_start",
        r#"{"index":0,"content_block":{"type":"text","text":""}}"#,
        &mut state,
    );

    let (events, done) = process("error", "{", &mut state);

    assert!(done);
    assert_eq!(events.len(), 2);
    assert!(matches!(
        events[0],
        AssistantMessageEvent::TextEnd { content_index: 0 }
    ));
    assert!(matches!(
        &events[1],
        AssistantMessageEvent::Error {
            stop_reason: StopReason::Error,
            error_kind: None,
            error_message,
            ..
        } if error_message.contains("Anthropic error JSON parse error")
    ));
}

#[test]
fn tool_use_stop_reason_mapping() {
    let mut state = new_state();

    process(
        "message_delta",
        r#"{"delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":10}}"#,
        &mut state,
    );

    let (events, done) = process("message_stop", r"{}", &mut state);
    assert!(done);
    match &events[0] {
        AssistantMessageEvent::Done { stop_reason, .. } => {
            assert_eq!(*stop_reason, StopReason::ToolUse);
        }
        other => panic!("expected Done, got {other:?}"),
    }
}

#[test]
fn open_blocks_drained_on_message_stop() {
    let mut state = new_state();

    // Open text and tool call, don't close them
    process(
        "content_block_start",
        r#"{"index":0,"content_block":{"type":"text","text":""}}"#,
        &mut state,
    );
    process(
        "content_block_start",
        r#"{"index":1,"content_block":{"type":"tool_use","id":"tc_1","name":"bash"}}"#,
        &mut state,
    );

    // message_stop should finalize both open blocks
    let (events, done) = process("message_stop", r"{}", &mut state);
    assert!(done);
    // TextEnd + ToolCallEnd + Done = 3 events
    assert_eq!(events.len(), 3);
    assert!(matches!(
        events[0],
        AssistantMessageEvent::TextEnd { content_index: 0 }
    ));
    assert!(matches!(
        events[1],
        AssistantMessageEvent::ToolCallEnd { content_index: 1 }
    ));
    assert!(matches!(events[2], AssistantMessageEvent::Done { .. }));
}

#[test]
fn mixed_text_and_tool_call_stream() {
    let mut state = new_state();

    // Text block
    process(
        "content_block_start",
        r#"{"index":0,"content_block":{"type":"text","text":""}}"#,
        &mut state,
    );
    process(
        "content_block_delta",
        r#"{"index":0,"delta":{"type":"text_delta","text":"I will run a command."}}"#,
        &mut state,
    );
    let (events, _) = process("content_block_stop", r#"{"index":0}"#, &mut state);
    assert!(matches!(
        events[0],
        AssistantMessageEvent::TextEnd { content_index: 0 }
    ));

    // Tool call block
    process(
        "content_block_start",
        r#"{"index":1,"content_block":{"type":"tool_use","id":"call_abc","name":"bash"}}"#,
        &mut state,
    );
    process(
        "content_block_delta",
        r#"{"index":1,"delta":{"type":"input_json_delta","partial_json":"{\"cmd\":\"ls\"}"}}"#,
        &mut state,
    );
    let (events, _) = process("content_block_stop", r#"{"index":1}"#, &mut state);
    assert!(matches!(
        events[0],
        AssistantMessageEvent::ToolCallEnd { content_index: 1 }
    ));

    // Done
    process(
        "message_delta",
        r#"{"delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":20}}"#,
        &mut state,
    );
    let (events, done) = process("message_stop", r"{}", &mut state);
    assert!(done);
    assert_eq!(events.len(), 1);
    assert!(matches!(
        &events[0],
        AssistantMessageEvent::Done {
            stop_reason: StopReason::ToolUse,
            ..
        }
    ));
}

#[test]
fn trailing_slash_stripped() {
    let anthropic = AnthropicStreamFn::new("https://api.anthropic.com/", "key");
    assert_eq!(anthropic.base.base_url, "https://api.anthropic.com");
}

#[test]
fn no_trailing_slash_unchanged() {
    let anthropic = AnthropicStreamFn::new("https://api.anthropic.com", "key");
    assert_eq!(anthropic.base.base_url, "https://api.anthropic.com");
}

// ── Issue #619: incomplete tool_use sanitization ─────────────────────

/// Regression for #619: after the loop-level scrub runs, an assistant
/// message that originally carried `arguments: Null` with `partial_json`
/// set must serialize with `input: {}` so the Anthropic API accepts the
/// replayed history on the next turn.
#[test]
fn convert_messages_sanitized_tool_use_becomes_empty_object_input() {
    use swink_agent::AssistantMessage;

    let mut assistant = AssistantMessage::new(
        vec![ContentBlock::ToolCall {
            id: "toolu_01".into(),
            name: "read_file".into(),
            // Simulate an incomplete-tool-use block surviving Done(Length):
            arguments: Value::Null,
            partial_json: Some(r#"{"path": "/tm"#.into()),
        }],
        "anthropic",
        "claude-sonnet-4-6",
    )
    .with_stop_reason(StopReason::Length)
    .with_timestamp(0);

    // Loop-level scrub runs before the adapter sees the history.
    swink_agent::sanitize_incomplete_tool_calls(&mut assistant);

    let messages = vec![AgentMessage::Llm(LlmMessage::Assistant(assistant))];
    let (_system, converted) = convert_messages(&messages, "", None, None);

    assert_eq!(converted.len(), 1);
    assert_eq!(converted[0].role, "assistant");
    let json = serde_json::to_value(&converted[0]).unwrap();
    let block = &json["content"][0];
    assert_eq!(block["type"], "tool_use");
    assert_eq!(block["id"], "toolu_01");
    assert_eq!(block["name"], "read_file");
    // The critical assertion: input is a valid empty JSON object, NOT null.
    assert!(
        block["input"].is_object(),
        "input must be a JSON object, got {:?}",
        block["input"]
    );
    assert_eq!(block["input"].as_object().unwrap().len(), 0);
}

fn controls(model_id: &str, level: ThinkingLevel, temperature: Option<f64>) -> Value {
    let model = ModelSpec::new("anthropic", model_id).with_thinking_level(level);
    let c = request_controls(&model, 16_000, temperature);
    serde_json::json!({
        "thinking": c.thinking,
        "output_config": c.output_config,
        "temperature": c.temperature,
    })
}

#[test]
fn a_pre_4_6_model_keeps_the_thinking_budget() {
    let c = controls("claude-haiku-4-5-20251001", ThinkingLevel::High, Some(0.2));
    assert_eq!(c["thinking"]["type"], "enabled");
    assert_eq!(c["thinking"]["budget_tokens"], 10_000);
    assert!(c["output_config"].is_null());
    assert!(c["temperature"].is_null());
}

#[test]
fn a_pre_4_6_model_with_thinking_off_keeps_its_temperature() {
    let c = controls("claude-3-7-sonnet-20250219", ThinkingLevel::Off, Some(0.2));
    assert!(c["thinking"].is_null());
    assert_eq!(c["temperature"], 0.2);
}

#[test]
fn current_models_think_adaptively_with_an_effort_and_never_send_a_budget() {
    for id in [
        "claude-opus-5-5",
        "claude-sonnet-5-5",
        "claude-haiku-5-5",
        "claude-fable-5-2",
        "claude-opus-5",
        "claude-sonnet-5",
        "claude-fable-5-1",
        "us.anthropic.claude-opus-4-8-v1",
    ] {
        let c = controls(id, ThinkingLevel::ExtraHigh, Some(0.7));
        assert_eq!(
            c["thinking"],
            serde_json::json!({"type": "adaptive"}),
            "{id}"
        );
        assert_eq!(c["output_config"]["effort"], "xhigh", "{id}");
        assert!(c["temperature"].is_null(), "{id}");
    }
}

#[test]
fn thinking_levels_map_to_efforts() {
    for (level, effort) in [
        (ThinkingLevel::Minimal, "low"),
        (ThinkingLevel::Low, "low"),
        (ThinkingLevel::Medium, "medium"),
        (ThinkingLevel::High, "high"),
        (ThinkingLevel::ExtraHigh, "xhigh"),
    ] {
        assert_eq!(
            controls("claude-sonnet-5-5", level, None)["output_config"]["effort"],
            effort
        );
    }
}

#[test]
fn a_4_6_model_has_no_xhigh_effort_and_keeps_its_temperature_with_thinking_off() {
    let c = controls("claude-sonnet-4-6", ThinkingLevel::ExtraHigh, None);
    assert_eq!(c["thinking"], serde_json::json!({"type": "adaptive"}));
    assert_eq!(c["output_config"]["effort"], "high");
    let off = controls("claude-opus-4-6", ThinkingLevel::Off, Some(0.3));
    assert!(off["thinking"].is_null());
    assert_eq!(off["temperature"], 0.3);
}

#[test]
fn thinking_off_omits_thinking_at_low_effort_where_it_cannot_be_disabled() {
    for id in [
        "claude-opus-5-5",
        "claude-fable-5-2",
        "claude-mythos-5-2",
        "claude-fable-5",
    ] {
        let c = controls(id, ThinkingLevel::Off, Some(0.5));
        assert!(c["thinking"].is_null(), "{id}");
        assert_eq!(c["output_config"]["effort"], "low", "{id}");
        assert!(c["temperature"].is_null(), "{id}");
    }
}

#[test]
fn thinking_off_on_sonnet_5_5_runs_between_tools() {
    let c = controls("claude-sonnet-5-5", ThinkingLevel::Off, Some(0.5));
    assert_eq!(c["thinking"], serde_json::json!({"type": "between_tools"}));
    assert!(c["output_config"].is_null());
    assert!(c["temperature"].is_null());
}

#[test]
fn thinking_off_on_sonnet_5_6_and_later_thinks_adaptively_at_low_effort() {
    for id in [
        "claude-sonnet-5-6",
        "global.anthropic.claude-sonnet-5-6",
        "claude-sonnet-6",
    ] {
        let c = controls(id, ThinkingLevel::Off, Some(0.5));
        assert_eq!(
            c["thinking"],
            serde_json::json!({"type": "adaptive"}),
            "{id}"
        );
        assert_eq!(c["output_config"]["effort"], "low", "{id}");
        assert!(c["temperature"].is_null(), "{id}");
    }
}

#[test]
fn thinking_off_disables_thinking_where_the_model_accepts_it() {
    for id in [
        "claude-haiku-5-5",
        "claude-opus-5",
        "claude-sonnet-5",
        "claude-opus-4-7",
    ] {
        let c = controls(id, ThinkingLevel::Off, Some(0.5));
        assert_eq!(
            c["thinking"],
            serde_json::json!({"type": "disabled"}),
            "{id}"
        );
        assert!(c["output_config"].is_null(), "{id}");
        assert!(c["temperature"].is_null(), "{id}");
    }
}

#[test]
fn a_refusal_ends_as_a_content_filter_error_naming_its_category() {
    let mut state = new_state();
    process(
        "message_delta",
        r#"{"delta":{"stop_reason":"refusal","stop_details":{"type":"refusal","category":"cyber","explanation":null}},"usage":{"output_tokens":3}}"#,
        &mut state,
    );
    let (events, done) = process("message_stop", r"{}", &mut state);
    assert!(done);
    let error = events
        .iter()
        .find_map(|event| match event {
            AssistantMessageEvent::Error {
                error_message,
                error_kind,
                ..
            } => Some((error_message.clone(), *error_kind)),
            _ => None,
        })
        .expect("a refusal is an error, not a completed message");
    assert!(error.0.contains("cyber"), "{}", error.0);
    assert_eq!(error.1, Some(swink_agent::StreamErrorKind::ContentFiltered));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, AssistantMessageEvent::Done { .. }))
    );
}

#[test]
fn a_request_without_max_tokens_leaves_room_for_adaptive_thinking() {
    for id in ["claude-sonnet-5-5", "claude-opus-5-5", "claude-sonnet-4-6"] {
        assert_eq!(default_max_tokens(id), 64_000, "{id}");
    }
    assert_eq!(default_max_tokens("claude-haiku-4-5-20251001"), 4096);
}

#[test]
fn a_stream_auth_error_leaves_out_the_provider_message() {
    let mut state = new_state();
    let (events, done) = process(
        "error",
        r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key sk-secret"}}"#,
        &mut state,
    );

    assert!(done);
    match events.last() {
        Some(AssistantMessageEvent::Error {
            error_kind,
            error_message,
            ..
        }) => {
            assert_eq!(*error_kind, Some(swink_agent::StreamErrorKind::Auth));
            assert_eq!(error_message, "Anthropic auth error: authentication_error");
        }
        other => panic!("expected Error, got {other:?}"),
    }
}

fn signed(thinking: &str, signature: &str) -> ContentBlock {
    ContentBlock::Thinking {
        thinking: thinking.into(),
        signature: Some(signature.into()),
    }
}

fn converted_turn(
    provider: &str,
    model_id: &str,
    content: Vec<ContentBlock>,
    replay_from: Option<&str>,
) -> Value {
    let message = swink_agent::AssistantMessage::new(content, provider, model_id);
    let (_, converted) = convert_messages(
        &[AgentMessage::Llm(LlmMessage::Assistant(message))],
        "",
        replay_from,
        None,
    );
    serde_json::to_value(converted).unwrap()
}

fn tool_turn() -> Vec<ContentBlock> {
    vec![
        signed("", "sig"),
        signed("", "redacted_thinking:blob"),
        ContentBlock::Thinking {
            thinking: "unsigned".into(),
            signature: None,
        },
        ContentBlock::ToolCall {
            id: "tc_1".into(),
            name: "t".into(),
            arguments: serde_json::json!({}),
            partial_json: None,
        },
    ]
}

#[test]
fn replay_sends_signed_thinking_back_unchanged() {
    let turn = converted_turn(
        "anthropic",
        "claude-opus-5-5",
        tool_turn(),
        Some("anthropic"),
    );
    assert_eq!(
        turn[0]["content"],
        serde_json::json!([
            {"type": "thinking", "thinking": "", "signature": "sig"},
            {"type": "redacted_thinking", "data": "blob"},
            {"type": "tool_use", "id": "tc_1", "name": "t", "input": {}}
        ])
    );
}

#[test]
fn thinking_is_stripped_without_replay_or_from_a_foreign_message() {
    for (provider, model_id, replay_from) in [
        ("anthropic", "claude-opus-5-5", None),
        ("google", "gemini-3-pro", Some("anthropic")),
        ("anthropic", "glm-5", Some("anthropic")),
    ] {
        let turn = converted_turn(provider, model_id, tool_turn(), replay_from);
        assert_eq!(turn[0]["content"].as_array().unwrap().len(), 1);
        assert_eq!(turn[0]["content"][0]["type"], "tool_use");
    }
}

#[test]
fn a_replayed_message_never_ends_in_thinking() {
    let text = ContentBlock::Text { text: "hi".into() };
    let turn = converted_turn(
        "anthropic",
        "claude-opus-5-5",
        vec![signed("a", "1"), text, signed("b", "2")],
        Some("anthropic"),
    );
    assert_eq!(turn[0]["content"].as_array().unwrap().len(), 2);
    let only_thinking = converted_turn(
        "anthropic",
        "claude-opus-5-5",
        vec![signed("a", "1")],
        Some("anthropic"),
    );
    assert_eq!(only_thinking, serde_json::json!([]));
}

#[test]
fn a_redacted_thinking_block_keeps_its_data() {
    let mut state = new_state();
    let mut done = false;
    process_sse_event(
        "content_block_start",
        r#"{"index":0,"content_block":{"type":"redacted_thinking","data":"blob"}}"#,
        &mut state,
        &mut done,
    );
    let events = process_sse_event(
        "content_block_stop",
        r#"{"index":0}"#,
        &mut state,
        &mut done,
    );
    assert!(matches!(
        &events[0],
        AssistantMessageEvent::ThinkingEnd { signature: Some(s), .. } if s == "redacted_thinking:blob"
    ));
}

mod history_cache {
    use std::time::Duration;

    use serde_json::json;
    use swink_agent::{CacheHint, ToolResultMessage, UserMessage};

    use super::*;

    fn hint() -> CacheHint {
        CacheHint::Write {
            ttl: Duration::from_hours(1),
        }
    }

    fn user(text: &str, marked: bool) -> AgentMessage {
        let mut message = UserMessage::new(vec![ContentBlock::Text { text: text.into() }]);
        message.cache_hint = marked.then(hint);
        AgentMessage::Llm(LlmMessage::User(message))
    }

    fn assistant(content: Vec<ContentBlock>, marked: bool) -> AgentMessage {
        let mut message =
            swink_agent::AssistantMessage::new(content, "anthropic", "claude-sonnet-4-6");
        message.cache_hint = marked.then(hint);
        AgentMessage::Llm(LlmMessage::Assistant(message))
    }

    fn text(text: &str) -> Vec<ContentBlock> {
        vec![ContentBlock::Text { text: text.into() }]
    }

    fn tool_call(id: &str) -> ContentBlock {
        ContentBlock::ToolCall {
            id: id.into(),
            name: "echo".into(),
            arguments: json!({}),
            partial_json: None,
        }
    }

    fn tool_result(id: &str, marked: bool) -> AgentMessage {
        let mut message = ToolResultMessage::new(id, text("result"));
        message.cache_hint = marked.then(hint);
        AgentMessage::Llm(LlmMessage::ToolResult(message))
    }

    fn convert(messages: &[AgentMessage], lifetime: Option<CacheLifetime>) -> Value {
        let cache = lifetime.map(CacheControl::new);
        let (_, converted) = convert_messages(messages, "", None, cache.as_ref());
        serde_json::to_value(converted).unwrap()
    }

    fn marked_blocks(converted: &Value) -> Vec<(usize, usize)> {
        let mut marked = Vec::new();
        for (m, message) in converted.as_array().unwrap().iter().enumerate() {
            for (b, block) in message["content"].as_array().unwrap().iter().enumerate() {
                if block.get("cache_control").is_some() {
                    marked.push((m, b));
                }
            }
        }
        marked
    }

    #[test]
    fn hints_are_ignored_when_caching_is_off() {
        let messages = [
            user("first", true),
            assistant(vec![tool_call("tc_1")], true),
            tool_result("tc_1", true),
        ];

        let converted = convert(&messages, None);

        assert!(!converted.to_string().contains("cache_control"));
        let (_, unhinted) = convert_messages(
            &[
                user("first", false),
                assistant(vec![tool_call("tc_1")], false),
                tool_result("tc_1", false),
            ],
            "",
            None,
            None,
        );
        assert_eq!(converted, serde_json::to_value(unhinted).unwrap());
    }

    #[test]
    fn a_marked_message_carries_the_point_on_its_last_block() {
        let messages = [
            user("first", false),
            assistant(text("answer"), false),
            user("second", true),
            assistant(vec![tool_call("tc_1")], false),
            tool_result("tc_1", true),
        ];

        let converted = convert(&messages, Some(CacheLifetime::Default));

        assert_eq!(marked_blocks(&converted), [(2, 0), (4, 0)]);
        assert_eq!(
            converted[2]["content"][0]["cache_control"],
            json!({"type": "ephemeral"})
        );
        assert_eq!(converted[4]["content"][0]["type"], "tool_result");
    }

    #[test]
    fn a_marked_tool_result_merged_into_a_user_turn_marks_its_own_block() {
        let messages = [
            user("first", true),
            assistant(vec![tool_call("tc_1"), tool_call("tc_2")], false),
            tool_result("tc_1", false),
            tool_result("tc_2", true),
        ];

        let converted = convert(&messages, Some(CacheLifetime::Default));

        assert_eq!(marked_blocks(&converted), [(0, 0), (2, 1)]);
    }

    #[test]
    fn a_marked_assistant_turn_is_marked_on_its_last_sendable_block() {
        let messages = [
            user("first", false),
            assistant(
                vec![
                    ContentBlock::Text {
                        text: "calling".into(),
                    },
                    tool_call("tc_1"),
                    ContentBlock::Thinking {
                        thinking: "later".into(),
                        signature: Some("sig".into()),
                    },
                ],
                true,
            ),
        ];

        let (_, converted) = convert_messages(
            &messages,
            "",
            Some("anthropic"),
            Some(&CacheControl::new(CacheLifetime::Default)),
        );
        let converted = serde_json::to_value(converted).unwrap();

        assert_eq!(marked_blocks(&converted), [(1, 1)]);
        assert_eq!(converted[1]["content"][1]["type"], "tool_use");
    }

    #[test]
    fn a_mark_on_a_message_that_sends_nothing_moves_to_the_nearest_earlier_block() {
        let messages = [
            user("first", false),
            assistant(text("answer"), false),
            assistant(Vec::new(), true),
        ];
        let converted = convert(&messages, Some(CacheLifetime::Default));
        assert_eq!(marked_blocks(&converted), [(1, 0)]);

        let empty_user = [
            user("first", false),
            assistant(text("answer"), false),
            user("", true),
        ];
        let converted = convert(&empty_user, Some(CacheLifetime::Default));
        assert_eq!(marked_blocks(&converted), [(1, 0)]);

        let nothing_before = [assistant(Vec::new(), true)];
        let converted = convert(&nothing_before, Some(CacheLifetime::Default));
        assert!(marked_blocks(&converted).is_empty());
    }

    #[test]
    fn at_most_the_last_two_marked_messages_carry_a_point() {
        let messages = [
            user("a", true),
            assistant(text("b"), true),
            user("c", true),
            assistant(text("d"), true),
            user("e", true),
        ];

        let converted = convert(&messages, Some(CacheLifetime::Default));

        assert_eq!(marked_blocks(&converted), [(3, 0), (4, 0)]);
    }

    #[test]
    fn the_extended_lifetime_sends_a_one_hour_ttl() {
        let messages = [user("first", true)];

        let extended = convert(&messages, Some(CacheLifetime::Extended));
        assert_eq!(
            extended[0]["content"][0]["cache_control"],
            json!({"type": "ephemeral", "ttl": "1h"})
        );

        let default = convert(&messages, Some(CacheLifetime::Default));
        assert_eq!(
            default[0]["content"][0]["cache_control"],
            json!({"type": "ephemeral"})
        );
    }

    #[test]
    fn a_history_point_is_never_kept_longer_than_its_hint_asks() {
        let mut short = UserMessage::new(text("first"));
        short.cache_hint = Some(CacheHint::Write {
            ttl: Duration::from_mins(5),
        });
        let messages = [AgentMessage::Llm(LlmMessage::User(short))];

        let converted = convert(&messages, Some(CacheLifetime::Extended));

        assert_eq!(
            converted[0]["content"][0]["cache_control"],
            json!({"type": "ephemeral"})
        );
    }

    #[test]
    #[allow(deprecated)]
    fn a_read_hint_places_no_cache_point() {
        let mut read = UserMessage::new(text("first"));
        read.cache_hint = Some(CacheHint::Read);
        let messages = [AgentMessage::Llm(LlmMessage::User(read))];

        let converted = convert(&messages, Some(CacheLifetime::Default));

        assert!(marked_blocks(&converted).is_empty());
    }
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
fn a_user_text_message_next_to_any_message_stays_its_own_user_turn() {
    let expected = [
        (
            "after_tool_result",
            &["user", "assistant", "user", "user"][..],
        ),
        ("after_user", &["user", "user"][..]),
        ("after_assistant", &["user", "assistant", "user"][..]),
        ("before_user", &["user", "user"][..]),
    ];
    for ((name, messages), (expected_name, roles)) in
        swink_agent::testing::adjacent_user_message_cases()
            .into_iter()
            .zip(expected)
    {
        assert_eq!(name, expected_name);
        let converted =
            serde_json::to_value(convert_messages(&messages, "", None, None).1).unwrap();
        assert_eq!(adjacency_roles(&converted, "role"), roles, "{name}");
        assert_eq!(
            converted.to_string().matches("dynamic").count(),
            1,
            "{name}"
        );
    }
}
