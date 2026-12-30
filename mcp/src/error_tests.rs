//! Tests for `error`.
#![cfg(test)]

use std::error::Error;

use serde_json::json;

use super::McpError;
use crate::elicitation::PendingToolCall;

fn pending() -> PendingToolCall {
    serde_json::from_value(json!({
        "server_name": "gmail",
        "tool_name": "send",
        "arguments": {},
        "request_state": "s",
        "requests": []
    }))
    .unwrap()
}

#[test]
fn new_variants_display_server_and_tool() {
    let cases = [
        (
            McpError::InputRequired {
                pending: Box::new(pending()),
            },
            "waiting for a person",
        ),
        (
            McpError::ElicitationDeclined {
                server: "gmail".into(),
                tool: "send".into(),
            },
            "declined",
        ),
        (
            McpError::PolicyBlocked {
                server: "gmail".into(),
                tool: "send".into(),
                message: "administrator blocked".into(),
                meta: json!({}),
            },
            "administrator blocked",
        ),
        (
            McpError::MissingClientCapability {
                server: "gmail".into(),
                tool: "send".into(),
                message: "needs confirmation".into(),
                data: None,
            },
            "client capability",
        ),
        (
            McpError::UnsupportedInputRequest {
                server: "gmail".into(),
                tool: "send".into(),
                kind: "url elicitation",
            },
            "url elicitation",
        ),
        (
            McpError::InputRoundsExceeded {
                server: "gmail".into(),
                tool: "send".into(),
                max_rounds: 10,
            },
            "10",
        ),
    ];

    for (error, expected) in cases {
        let text = error.to_string();
        assert!(text.contains(expected), "{text}");
        assert!(text.contains("gmail"), "{text}");
        assert!(text.contains("send"), "{text}");
        assert!(error.source().is_none());
        assert!(error.http_failure().is_none());
    }
}
