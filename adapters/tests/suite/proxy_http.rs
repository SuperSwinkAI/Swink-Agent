//! Integration tests for the HTTP/SSE proxy functionality (`ProxyStreamFn`).
//!
//! These tests exercise the public API end-to-end by standing up a mock HTTP
//! server (wiremock) and verifying that `ProxyStreamFn` correctly sends
//! requests and reconstructs `AssistantMessageEvent` streams from SSE
//! responses.

use std::sync::{Arc, Mutex};

use futures::StreamExt;
use swink_agent::{
    AssistantMessageEvent, ContentBlock, ModelSpec, StopReason, StreamFn, StreamOptions,
    accumulate_message,
};
use swink_agent_adapters::ProxyStreamFn;
use tokio_util::sync::CancellationToken;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use crate::common::{notify_on_request, sse_response, test_context};

// ── Helpers ──────────────────────────────────────────────────────────────────

fn test_model() -> ModelSpec {
    ModelSpec::new("test", "test-model")
}

fn text_only_sse_body() -> String {
    [
        r#"data: {"type":"start"}"#,
        "",
        r#"data: {"type":"text_start","content_index":0}"#,
        "",
        r#"data: {"type":"text_delta","content_index":0,"delta":"hello"}"#,
        "",
        r#"data: {"type":"text_end","content_index":0}"#,
        "",
        r#"data: {"type":"done","stop_reason":"stop","usage":{"input":10,"output":20,"cache_read":0,"cache_write":0,"total":30},"cost":{"input":0.01,"output":0.02,"cache_read":0.0,"cache_write":0.0,"total":0.03}}"#,
        "",
        "",
    ]
    .join("\n")
}

fn text_and_tool_call_sse_body() -> String {
    [
        r#"data: {"type":"start"}"#,
        "",
        r#"data: {"type":"text_start","content_index":0}"#,
        "",
        r#"data: {"type":"text_delta","content_index":0,"delta":"Let me read that."}"#,
        "",
        r#"data: {"type":"text_end","content_index":0}"#,
        "",
        r#"data: {"type":"tool_call_start","content_index":1,"id":"tc_1","name":"read_file"}"#,
        "",
        r#"data: {"type":"tool_call_delta","content_index":1,"delta":"{\"path\":"}"#,
        "",
        r#"data: {"type":"tool_call_delta","content_index":1,"delta":"\"foo.rs\"}"}"#,
        "",
        r#"data: {"type":"tool_call_end","content_index":1}"#,
        "",
        r#"data: {"type":"done","stop_reason":"tool_use","usage":{"input":15,"output":25,"cache_read":0,"cache_write":0,"total":40},"cost":{"input":0.015,"output":0.025,"cache_read":0.0,"cache_write":0.0,"total":0.04}}"#,
        "",
        "",
    ]
    .join("\n")
}

async fn collect_events(proxy: &ProxyStreamFn) -> Vec<AssistantMessageEvent> {
    collect_events_with_options(proxy, StreamOptions::default()).await
}

async fn collect_events_with_options(
    proxy: &ProxyStreamFn,
    options: StreamOptions,
) -> Vec<AssistantMessageEvent> {
    let model = test_model();
    let context = test_context();
    let token = CancellationToken::new();
    let stream = proxy.stream(&model, &context, &options, token);
    stream.collect::<Vec<_>>().await
}

// ── 5.1: Successful stream reconstructs correct AssistantMessage ─────────

#[tokio::test]
async fn successful_stream_reconstructs_message() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/stream"))
        .respond_with(sse_response(&text_only_sse_body()))
        .mount(&server)
        .await;

    let proxy = ProxyStreamFn::new(server.uri(), "test-token");
    let events = collect_events(&proxy).await;
    let msg = accumulate_message(events, "test", "test-model").expect("accumulate should succeed");

    assert_eq!(msg.content.len(), 1);
    assert_eq!(
        msg.content[0],
        ContentBlock::Text {
            text: "hello".into(),
        }
    );
    assert_eq!(msg.stop_reason, StopReason::Stop);
    assert_eq!(msg.usage.input, 10);
    assert_eq!(msg.usage.output, 20);
    assert!((msg.cost.total - 0.03).abs() < f64::EPSILON);
}

// ── 5.2: Text + tool call reconstructs correctly ────────────────────────

#[tokio::test]
async fn text_and_tool_call_reconstruct_correctly() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/stream"))
        .respond_with(sse_response(&text_and_tool_call_sse_body()))
        .mount(&server)
        .await;

    let proxy = ProxyStreamFn::new(server.uri(), "test-token");
    let events = collect_events(&proxy).await;
    let msg = accumulate_message(events, "test", "test-model").expect("accumulate should succeed");

    assert_eq!(msg.content.len(), 2);
    assert_eq!(
        msg.content[0],
        ContentBlock::Text {
            text: "Let me read that.".into(),
        }
    );
    match &msg.content[1] {
        ContentBlock::ToolCall {
            id,
            name,
            arguments,
            ..
        } => {
            assert_eq!(id, "tc_1");
            assert_eq!(name, "read_file");
            assert_eq!(arguments["path"], "foo.rs");
        }
        other => panic!("expected ToolCall, got {other:?}"),
    }
    assert_eq!(msg.stop_reason, StopReason::ToolUse);
}

// ── 5.3: Bearer token is sent in Authorization header ───────────────────

#[tokio::test]
async fn bearer_token_sent_in_auth_header() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/stream"))
        .and(header("Authorization", "Bearer test-token"))
        .respond_with(sse_response(&text_only_sse_body()))
        .expect(1)
        .mount(&server)
        .await;

    let proxy = ProxyStreamFn::new(server.uri(), "test-token");
    let events = collect_events(&proxy).await;

    // If the header did not match, the mock would not respond and we would
    // get an error. Verify we got a successful stream instead.
    let has_start = events
        .iter()
        .any(|e| matches!(e, AssistantMessageEvent::Start));
    assert!(has_start, "expected Start event from authenticated request");
}

// ── 5.4: Connection failure produces network error ──────────────────────

#[tokio::test]
async fn connection_failure_produces_network_error() {
    // Port 1 is privileged and will refuse connections.
    let proxy = ProxyStreamFn::new("http://127.0.0.1:1", "token");
    let events = collect_events(&proxy).await;

    assert_eq!(events.len(), 2);
    assert!(matches!(events[0], AssistantMessageEvent::Start));
    match &events[1] {
        AssistantMessageEvent::Error {
            error_message,
            stop_reason,
            ..
        } => {
            assert_eq!(*stop_reason, StopReason::Error);
            assert!(
                error_message.contains("network error"),
                "expected 'network error', got: {error_message}"
            );
        }
        other => panic!("expected Error event, got {other:?}"),
    }
}

// ── 5.5: 401 response produces authentication failure ───────────────────

#[tokio::test]
async fn http_401_produces_auth_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/stream"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&server)
        .await;

    let proxy = ProxyStreamFn::new(server.uri(), "bad-token");
    let events = collect_events(&proxy).await;

    assert_eq!(events.len(), 2);
    assert!(matches!(events[0], AssistantMessageEvent::Start));
    match &events[1] {
        AssistantMessageEvent::Error {
            error_message,
            stop_reason,
            ..
        } => {
            assert_eq!(*stop_reason, StopReason::Error);
            assert!(
                error_message.contains("auth error"),
                "expected 'auth error', got: {error_message}"
            );
        }
        other => panic!("expected Error event, got {other:?}"),
    }
}

// ── 5.6: 429 response produces rate limit error ─────────────────────────

#[tokio::test]
async fn http_429_produces_rate_limit_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/stream"))
        .respond_with(ResponseTemplate::new(429))
        .mount(&server)
        .await;

    let proxy = ProxyStreamFn::new(server.uri(), "token");
    let events = collect_events(&proxy).await;

    assert_eq!(events.len(), 2);
    assert!(matches!(events[0], AssistantMessageEvent::Start));
    match &events[1] {
        AssistantMessageEvent::Error {
            error_message,
            stop_reason,
            ..
        } => {
            assert_eq!(*stop_reason, StopReason::Error);
            assert!(
                error_message.contains("rate limit"),
                "expected 'rate limit', got: {error_message}"
            );
            assert!(
                error_message.contains("429"),
                "expected '429', got: {error_message}"
            );
        }
        other => panic!("expected Error event, got {other:?}"),
    }
}

#[tokio::test]
async fn http_429_reports_rate_limit_headers_and_body() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/stream"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("x-ratelimit-remaining-requests", "0")
                .insert_header("retry-after", "17")
                .set_body_string(r#"{"error":{"message":"slow down","type":"rate_limit"}}"#),
        )
        .mount(&server)
        .await;

    let seen: Arc<Mutex<Option<swink_agent::RateLimitSnapshot>>> = Arc::new(Mutex::new(None));
    let sink = Arc::clone(&seen);
    let options = StreamOptions::default()
        .with_on_rate_limit(Arc::new(move |s| *sink.lock().unwrap() = Some(s.clone())));

    let proxy = ProxyStreamFn::new(server.uri(), "token");
    let events = collect_events_with_options(&proxy, options).await;

    assert_eq!(events.len(), 2);
    assert!(matches!(events[0], AssistantMessageEvent::Start));
    match &events[1] {
        AssistantMessageEvent::Error {
            error_message,
            error_kind,
            ..
        } => {
            assert!(
                error_message.contains("slow down"),
                "expected response body diagnostic, got: {error_message}"
            );
            assert_eq!(*error_kind, Some(swink_agent::StreamErrorKind::Throttled));
        }
        other => panic!("expected Error event, got {other:?}"),
    }

    let snapshot = seen.lock().unwrap().clone().expect("callback fired on 429");
    assert_eq!(snapshot.remaining_requests, Some(0));
    assert_eq!(snapshot.resets_in, Some(std::time::Duration::from_secs(17)));
}

#[tokio::test]
async fn proxy_on_raw_payload_observes_runtime_sse_lines() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/stream"))
        .respond_with(sse_response(&text_only_sse_body()))
        .mount(&server)
        .await;

    let observed = Arc::new(Mutex::new(Vec::<String>::new()));
    let callback_lines = Arc::clone(&observed);
    let options = StreamOptions::default().with_on_raw_payload(Arc::new(move |line: &str| {
        callback_lines
            .lock()
            .expect("callback buffer poisoned")
            .push(line.to_owned());
    }));

    let proxy = ProxyStreamFn::new(server.uri(), "test-token");
    let events = collect_events_with_options(&proxy, options).await;
    let observed = observed.lock().expect("callback buffer poisoned").clone();

    assert!(
        events
            .iter()
            .any(|event| matches!(event, AssistantMessageEvent::Done { .. })),
        "expected runtime stream to complete successfully"
    );
    assert_eq!(
        observed,
        vec![
            r#"{"type":"start"}"#.to_string(),
            r#"{"type":"text_start","content_index":0}"#.to_string(),
            r#"{"type":"text_delta","content_index":0,"delta":"hello"}"#.to_string(),
            r#"{"type":"text_end","content_index":0}"#.to_string(),
            r#"{"type":"done","stop_reason":"stop","usage":{"input":10,"output":20,"cache_read":0,"cache_write":0,"total":30},"cost":{"input":0.01,"output":0.02,"cache_read":0.0,"cache_write":0.0,"total":0.03}}"#.to_string(),
        ]
    );
}

// ── 5.7: 504 response produces network error ───────────────────────────

#[tokio::test]
async fn http_504_produces_network_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/stream"))
        .respond_with(ResponseTemplate::new(504))
        .mount(&server)
        .await;

    let proxy = ProxyStreamFn::new(server.uri(), "token");
    let events = collect_events(&proxy).await;

    assert_eq!(events.len(), 2);
    assert!(matches!(events[0], AssistantMessageEvent::Start));
    match &events[1] {
        AssistantMessageEvent::Error {
            error_message,
            stop_reason,
            ..
        } => {
            assert_eq!(*stop_reason, StopReason::Error);
            assert!(
                error_message.contains("server error"),
                "expected 'server error', got: {error_message}"
            );
        }
        other => panic!("expected Error event, got {other:?}"),
    }
}

// ── 5.8: Malformed SSE event produces stream error ──────────────────────

#[tokio::test]
async fn malformed_sse_event_produces_stream_error() {
    let body = [
        r#"data: {"type":"start"}"#,
        "",
        "data: {not valid json at all!!!}",
        "",
        "",
    ]
    .join("\n");

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/stream"))
        .respond_with(sse_response(&body))
        .mount(&server)
        .await;

    let proxy = ProxyStreamFn::new(server.uri(), "token");
    let events = collect_events(&proxy).await;

    let error = events
        .iter()
        .find(|event| matches!(event, AssistantMessageEvent::Error { .. }))
        .expect("expected terminal error");
    match error {
        AssistantMessageEvent::Error {
            error_message,
            error_kind,
            ..
        } => {
            assert!(
                error_message.contains("malformed SSE event JSON"),
                "expected malformed-JSON diagnostic, got: {error_message}"
            );
            assert_eq!(
                *error_kind, None,
                "malformed proxy payloads must not be marked retryable network errors"
            );
        }
        other => panic!("expected Error event, got {other:?}"),
    }
}

// ── 5.9: Mid-stream disconnect produces network error ───────────────────

#[tokio::test]
async fn mid_stream_disconnect_produces_network_error() {
    // Return a partial SSE stream: start event but no terminal event.
    // The stream will end without a Done/Error, which the proxy treats
    // as an unexpected disconnect.
    let body = [
        r#"data: {"type":"start"}"#,
        "",
        r#"data: {"type":"text_start","content_index":0}"#,
        "",
        r#"data: {"type":"text_delta","content_index":0,"delta":"partial"}"#,
        "",
        "",
    ]
    .join("\n");

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/stream"))
        .respond_with(sse_response(&body))
        .mount(&server)
        .await;

    let proxy = ProxyStreamFn::new(server.uri(), "token");
    let events = collect_events(&proxy).await;

    let last = events.last().expect("should have at least one event");
    match last {
        AssistantMessageEvent::Error {
            error_message,
            stop_reason,
            ..
        } => {
            assert_eq!(*stop_reason, StopReason::Error);
            assert!(
                error_message.contains("network error"),
                "expected 'network error', got: {error_message}"
            );
        }
        other => panic!("expected terminal Error event, got {other:?}"),
    }
}

#[tokio::test]
async fn done_sentinel_without_protocol_terminal_produces_stream_error() {
    let body = [
        r#"data: {"type":"start"}"#,
        "",
        r#"data: {"type":"text_start","content_index":0}"#,
        "",
        r#"data: {"type":"text_delta","content_index":0,"delta":"partial"}"#,
        "",
        r#"data: {"type":"text_end","content_index":0}"#,
        "",
        "data: [DONE]",
        "",
        "",
    ]
    .join("\n");

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/stream"))
        .respond_with(sse_response(&body))
        .mount(&server)
        .await;

    let proxy = ProxyStreamFn::new(server.uri(), "token");
    let events = collect_events(&proxy).await;

    assert!(
        !events
            .iter()
            .any(|event| matches!(event, AssistantMessageEvent::Done { .. })),
        "expected missing protocol terminal to avoid emitting Done: {events:?}"
    );

    let last = events.last().expect("should have at least one event");
    match last {
        AssistantMessageEvent::Error {
            error_message,
            stop_reason,
            error_kind,
            ..
        } => {
            assert_eq!(*stop_reason, StopReason::Error);
            assert!(
                error_message.contains("protocol terminal event"),
                "expected terminal-event diagnostic, got: {error_message}"
            );
            assert_eq!(
                *error_kind, None,
                "protocol faults must not be marked retryable network errors"
            );
        }
        other => panic!("expected terminal Error event, got {other:?}"),
    }
}

// ── 5.10: Cancellation drops connection and yields Aborted ──────────────

#[tokio::test]
async fn cancellation_yields_aborted() {
    // Build a slow SSE response: start event, then a long delay before done.
    let body = text_only_sse_body();
    let (slow_response, request_seen) =
        notify_on_request(sse_response(&body).set_delay(std::time::Duration::from_secs(30)));

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/stream"))
        .respond_with(slow_response)
        .mount(&server)
        .await;

    let proxy = ProxyStreamFn::new(server.uri(), "token");
    let model = test_model();
    let context = test_context();
    let options = StreamOptions::default();
    let token = CancellationToken::new();

    let cancel_token = token.clone();
    let events_handle = tokio::spawn(async move {
        proxy
            .stream(&model, &context, &options, token)
            .collect::<Vec<_>>()
            .await
    });

    request_seen.notified().await;
    cancel_token.cancel();
    let events = events_handle.await.expect("stream task should complete");

    let has_aborted = events.iter().any(|e| match e {
        AssistantMessageEvent::Error { stop_reason, .. } => *stop_reason == StopReason::Aborted,
        _ => false,
    });
    assert!(
        has_aborted,
        "expected an Aborted event after cancellation, got: {events:?}"
    );
}

// ── ServingOptions::extra is not supported by the proxy protocol ─────────

/// The proxy wire protocol has no channel for `ServingOptions::extra`; the
/// adapter warns and drops the keys. The request body must be unchanged —
/// no extra key may appear anywhere in it.
#[tokio::test]
async fn serving_extra_is_dropped_and_body_unchanged() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/stream"))
        .respond_with(sse_response(&text_only_sse_body()))
        .expect(1)
        .mount(&server)
        .await;

    let proxy = ProxyStreamFn::new(server.uri(), "test-token");
    let options = StreamOptions::default().with_temperature(0.7).with_serving(
        swink_agent::ServingOptions::default().with_extra(std::collections::BTreeMap::from([(
            "top_k".to_string(),
            serde_json::json!(40),
        )])),
    );
    let events = collect_events_with_options(&proxy, options).await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AssistantMessageEvent::Done { .. })),
        "stream should still complete normally: {events:?}"
    );

    let received = server.received_requests().await.expect("request log");
    let raw = String::from_utf8(received[0].body.clone()).expect("utf8 body");
    assert!(
        !raw.contains("top_k"),
        "extra keys must not reach the proxy body: {raw}"
    );
    let body: serde_json::Value = serde_json::from_str(&raw).expect("JSON body");
    let option_keys: Vec<&str> = body["options"]
        .as_object()
        .expect("options object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        option_keys,
        vec!["temperature"],
        "proxy options schema must stay fixed: {raw}"
    );
}

#[tokio::test]
async fn the_cache_strategy_does_not_change_the_request_body() {
    let mut bodies = Vec::new();
    for (strategy, hinted) in [
        (swink_agent::CacheStrategy::None, false),
        (swink_agent::CacheStrategy::Auto, true),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(sse_response(&text_only_sse_body()))
            .mount(&server)
            .await;
        let proxy = ProxyStreamFn::new(server.uri(), "token");
        let mut message = swink_agent::UserMessage::new(vec![ContentBlock::Text {
            text: "hello".into(),
        }])
        .with_timestamp(0);
        if hinted {
            message.cache_hint = Some(swink_agent::CacheHint::Write {
                ttl: std::time::Duration::from_mins(5),
            });
        }
        let context = swink_agent::AgentContext::new(
            "system",
            vec![swink_agent::AgentMessage::Llm(
                swink_agent::LlmMessage::User(message),
            )],
            Vec::new(),
        );
        let options = StreamOptions::default().with_cache_strategy(strategy);
        proxy
            .stream(&test_model(), &context, &options, CancellationToken::new())
            .collect::<Vec<_>>()
            .await;
        let request = server.received_requests().await.unwrap().remove(0);
        bodies.push(request.body_json::<serde_json::Value>().unwrap());
    }

    assert_eq!(bodies[0], bodies[1]);
    assert!(!bodies[1].to_string().contains("cache_hint"));
}
