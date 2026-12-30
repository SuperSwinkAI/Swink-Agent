use std::collections::HashMap;
use std::fmt::Debug;
use std::time::Duration;

use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use swink_agent::{
    AssistantMessage, CacheHint, ContentBlock, Cost, ImageSource, LlmMessage, StopReason,
    StreamErrorKind, ToolResultMessage, Usage, UserMessage,
};

#[track_caller]
fn assert_wire<T: Serialize + DeserializeOwned + Debug>(value: &T, golden: &Value) {
    assert_eq!(&serde_json::to_value(value).unwrap(), golden, "{value:?}");
    let parsed: T = serde_json::from_value(golden.clone()).unwrap();
    assert_eq!(
        &serde_json::to_value(&parsed).unwrap(),
        golden,
        "{parsed:?}"
    );
}

#[test]
fn content_block_wire_format() {
    for (block, golden) in [
        (
            ContentBlock::Text { text: "hi".into() },
            json!({"type": "text", "text": "hi"}),
        ),
        (
            ContentBlock::Thinking {
                thinking: "hmm".into(),
                signature: Some("sig".into()),
            },
            json!({"type": "thinking", "thinking": "hmm", "signature": "sig"}),
        ),
        (
            ContentBlock::Thinking {
                thinking: String::new(),
                signature: None,
            },
            json!({"type": "thinking", "thinking": "", "signature": null}),
        ),
        (
            ContentBlock::ToolCall {
                id: "tc_1".into(),
                name: "read_file".into(),
                arguments: json!({"path": "a.txt"}),
                partial_json: None,
            },
            json!({
                "type": "tool_call",
                "id": "tc_1",
                "name": "read_file",
                "arguments": {"path": "a.txt"},
                "partial_json": null
            }),
        ),
        (
            ContentBlock::Image {
                source: ImageSource::Base64 {
                    media_type: "image/png".into(),
                    data: "AAAA".into(),
                },
            },
            json!({
                "type": "image",
                "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}
            }),
        ),
        (
            ContentBlock::Image {
                source: ImageSource::Url {
                    url: "https://example.com/a.png".into(),
                    media_type: "image/png".into(),
                },
            },
            json!({
                "type": "image",
                "source": {
                    "type": "url",
                    "url": "https://example.com/a.png",
                    "media_type": "image/png"
                }
            }),
        ),
        (
            ContentBlock::Image {
                source: ImageSource::File {
                    path: "a.png".into(),
                    media_type: "image/png".into(),
                },
            },
            json!({
                "type": "image",
                "source": {"type": "file", "path": "a.png", "media_type": "image/png"}
            }),
        ),
        (
            ContentBlock::Extension {
                type_name: "audio".into(),
                data: json!({"ms": 5}),
            },
            json!({"type": "extension", "type_name": "audio", "data": {"ms": 5}}),
        ),
    ] {
        assert_wire(&block, &golden);
    }
}

#[test]
fn stop_reason_wire_format() {
    for (reason, golden) in [
        (StopReason::Stop, "stop"),
        (StopReason::Length, "length"),
        (StopReason::ToolUse, "tool_use"),
        (StopReason::Aborted, "aborted"),
        (StopReason::Error, "error"),
        (StopReason::Transfer, "transfer"),
    ] {
        assert_wire(&reason, &json!(golden));
    }
}

#[test]
fn stream_error_kind_wire_format() {
    for (kind, golden) in [
        (StreamErrorKind::Throttled, "throttled"),
        (
            StreamErrorKind::ContextWindowExceeded,
            "context_window_exceeded",
        ),
        (StreamErrorKind::Auth, "auth"),
        (StreamErrorKind::Network, "network"),
        (StreamErrorKind::ContentFiltered, "content_filtered"),
        (StreamErrorKind::ModelRetired, "model_retired"),
    ] {
        assert_wire(&kind, &json!(golden));
    }
}

#[test]
fn user_message_wire_format() {
    let message = UserMessage::new(vec![ContentBlock::Text { text: "hi".into() }]);
    assert_wire(
        &LlmMessage::User(message.clone().with_timestamp(1)),
        &json!({"role": "user", "content": [{"type": "text", "text": "hi"}], "timestamp": 1}),
    );
    assert_wire(
        &LlmMessage::User(message.with_timestamp(1).with_cache_hint(CacheHint::Write {
            ttl: Duration::from_secs(300),
        })),
        &json!({
            "role": "user",
            "content": [{"type": "text", "text": "hi"}],
            "timestamp": 1,
            "cache_hint": {"action": "write", "ttl": 300}
        }),
    );
}

#[allow(deprecated)]
#[test]
fn assistant_message_wire_format() {
    let message = AssistantMessage::new(vec![], "anthropic", "claude-opus-5-5").with_timestamp(2);
    assert_wire(
        &LlmMessage::Assistant(message.clone()),
        &json!({
            "role": "assistant",
            "content": [],
            "provider": "anthropic",
            "model_id": "claude-opus-5-5",
            "usage": {"input": 0, "output": 0, "cache_read": 0, "cache_write": 0, "total": 0},
            "cost": {
                "input": 0.0, "output": 0.0, "cache_read": 0.0, "cache_write": 0.0, "total": 0.0
            },
            "stop_reason": "stop",
            "error_message": null,
            "timestamp": 2
        }),
    );
    assert_wire(
        &LlmMessage::Assistant(
            message
                .with_served_model_id("served")
                .with_usage(
                    Usage::default()
                        .with_input(1)
                        .with_output(2)
                        .with_cache_read(3)
                        .with_cache_write(4)
                        .with_total(10)
                        .with_extra(HashMap::from([("reasoning".into(), 5)])),
                )
                .with_cost(
                    Cost::default()
                        .with_input(0.5)
                        .with_output(1.5)
                        .with_cache_read(0.25)
                        .with_cache_write(0.75)
                        .with_total(3.0)
                        .with_extra(HashMap::from([("search".into(), 0.125)])),
                )
                .with_stop_reason(StopReason::Error)
                .with_error_message("slow down")
                .with_error_kind(StreamErrorKind::Throttled)
                .with_cache_hint(CacheHint::Read),
        ),
        &json!({
            "role": "assistant",
            "content": [],
            "provider": "anthropic",
            "model_id": "claude-opus-5-5",
            "served_model_id": "served",
            "usage": {
                "input": 1, "output": 2, "cache_read": 3, "cache_write": 4, "total": 10,
                "extra": {"reasoning": 5}
            },
            "cost": {
                "input": 0.5, "output": 1.5, "cache_read": 0.25, "cache_write": 0.75, "total": 3.0,
                "extra": {"search": 0.125}
            },
            "stop_reason": "error",
            "error_message": "slow down",
            "error_kind": "throttled",
            "timestamp": 2,
            "cache_hint": {"action": "read"}
        }),
    );
}

#[test]
fn tool_result_message_wire_format() {
    assert_wire(
        &LlmMessage::ToolResult(
            ToolResultMessage::new("tc_1", vec![ContentBlock::Text { text: "ok".into() }])
                .with_is_error(true)
                .with_details(json!({"lines": 3}))
                .with_timestamp(3),
        ),
        &json!({
            "role": "tool_result",
            "tool_call_id": "tc_1",
            "content": [{"type": "text", "text": "ok"}],
            "is_error": true,
            "timestamp": 3,
            "details": {"lines": 3}
        }),
    );
}
