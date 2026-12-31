//! Tests for `elicitation`.
#![cfg(test)]

use rmcp::model::InputRequiredResult;
use serde_json::json;

use super::*;

fn input_required(requests: &serde_json::Value) -> InputRequiredResult {
    serde_json::from_value(json!({
        "resultType": "input_required",
        "inputRequests": requests,
        "requestState": "opaque",
    }))
    .unwrap()
}

fn form(property: &serde_json::Value) -> serde_json::Value {
    json!({"method": "elicitation/create", "params": {
        "mode": "form",
        "message": "**Send**",
        "requestedSchema": {
            "type": "object",
            "required": ["approval_choice"],
            "properties": {"approval_choice": property}
        }
    }})
}

#[test]
fn result_meta_is_kept_on_the_pending_call_and_each_request() {
    let meta = json!({"isConfirmation": true, "title": "Confirm Trash"});
    let result: InputRequiredResult = serde_json::from_value(json!({
        "resultType": "input_required",
        "inputRequests": {"ok": form(&json!({"type": "string"}))},
        "_meta": meta,
    }))
    .unwrap();

    let pending = pending_from_rmcp("gmail", "trash", json!({}), result).unwrap();

    assert_eq!(pending.meta.as_ref(), Some(&meta));
    assert_eq!(pending.requests[0].result_meta.as_ref(), Some(&meta));
    let stored = serde_json::to_string(&pending).unwrap();
    let restored: PendingToolCall = serde_json::from_str(&stored).unwrap();
    assert_eq!(restored, pending);
}

#[test]
fn a_pending_call_stored_before_result_meta_existed_still_loads() {
    let pending: PendingToolCall = serde_json::from_value(json!({
        "server_name": "gmail",
        "tool_name": "send",
        "arguments": {},
        "request_state": null,
        "requests": [{
            "key": "ok",
            "server_name": "gmail",
            "tool_name": "send",
            "message": "Send?",
            "fields": [],
            "schema": {},
        }],
    }))
    .unwrap();

    assert_eq!(pending.meta, None);
    assert_eq!(pending.requests[0].result_meta, None);
}

#[test]
fn form_request_converts_with_choices_in_order() {
    let result = input_required(&json!({"approval_choice": form(&json!({
        "type": "string",
        "title": "Allow?",
        "enum": ["ALLOW_ONCE", "DENY_ONCE"],
        "enumNames": ["Allow once", "Don't allow"]
    }))}));

    let pending = pending_from_rmcp("gmail", "send", json!({"to": "a"}), result).unwrap();

    assert_eq!(pending.server_name, "gmail");
    assert_eq!(pending.tool_name, "send");
    assert_eq!(pending.arguments, json!({"to": "a"}));
    assert_eq!(pending.request_state.as_deref(), Some("opaque"));
    let request = &pending.requests[0];
    assert_eq!(request.key, "approval_choice");
    assert_eq!(request.message, "**Send**");
    assert_eq!(request.schema["required"], json!(["approval_choice"]));
    let field = &request.fields[0];
    assert_eq!(field.name, "approval_choice");
    assert_eq!(field.title.as_deref(), Some("Allow?"));
    assert!(field.required);
    let choices: Vec<_> = field
        .choices
        .iter()
        .map(|choice| (choice.value.as_str(), choice.label.as_str()))
        .collect();
    assert_eq!(
        choices,
        [("ALLOW_ONCE", "Allow once"), ("DENY_ONCE", "Don't allow")]
    );
}

#[test]
fn missing_enum_names_use_the_value_as_label() {
    let result = input_required(&json!({"approval_choice": form(&json!({
        "type": "string",
        "enum": ["YES", "NO"]
    }))}));

    let pending = pending_from_rmcp("s", "t", json!({}), result).unwrap();

    let field = &pending.requests[0].fields[0];
    assert_eq!(field.title, None);
    assert_eq!(field.choices[0].label, "YES");
    assert_eq!(field.choices[1].label, "NO");
}

#[test]
fn url_request_is_unsupported() {
    let result = input_required(&json!({"open": {"method": "elicitation/create", "params": {
        "mode": "url",
        "message": "open",
        "url": "https://example.com",
        "elicitationId": "e"
    }}}));

    assert_eq!(
        pending_from_rmcp("s", "t", json!({}), result).unwrap_err(),
        "url elicitation"
    );
}

#[test]
fn pending_call_round_trips_through_json() {
    let result = input_required(&json!({"approval_choice": form(&json!({
        "type": "string",
        "enum": ["YES"]
    }))}));
    let pending = pending_from_rmcp("s", "t", json!({"n": 1}), result).unwrap();

    let restored: PendingToolCall =
        serde_json::from_str(&serde_json::to_string(&pending).unwrap()).unwrap();

    assert_eq!(restored, pending);
}

#[test]
fn responses_serialize_as_mcp_elicitation_results() {
    let accept = ElicitationResponse::Accept(
        std::iter::once(("approval_choice".to_string(), json!("ALLOW_ONCE"))).collect(),
    );

    assert_eq!(
        serde_json::to_value(&accept).unwrap(),
        json!({"action": "accept", "content": {"approval_choice": "ALLOW_ONCE"}})
    );
    assert_eq!(
        serde_json::to_value(ElicitationResponse::Decline).unwrap(),
        json!({"action": "decline"})
    );
    assert_eq!(
        serde_json::to_value(ElicitationResponse::Cancel).unwrap(),
        json!({"action": "cancel"})
    );
    let restored: ElicitationResponse =
        serde_json::from_value(json!({"action": "decline"})).unwrap();
    assert_eq!(restored, ElicitationResponse::Decline);
}

#[test]
fn multi_select_choices_are_read_from_items() {
    let untitled = pending_from_rmcp(
        "gmail",
        "send",
        json!({}),
        input_required(&json!({
            "k": form(&json!({"type": "array", "items": {"type": "string", "enum": ["A", "B"]}}))
        })),
    )
    .unwrap();
    let titled = pending_from_rmcp(
        "gmail",
        "send",
        json!({}),
        input_required(&json!({
            "k": form(&json!({"type": "array", "items": {"anyOf": [
                {"const": "A", "title": "First"},
                {"const": "B", "title": "Second"}
            ]}}))
        })),
    )
    .unwrap();

    let pairs = |pending: &PendingToolCall| -> Vec<(String, String)> {
        pending.requests[0].fields[0]
            .choices
            .iter()
            .map(|choice| (choice.value.clone(), choice.label.clone()))
            .collect()
    };
    assert_eq!(
        pairs(&untitled),
        [
            ("A".to_string(), "A".to_string()),
            ("B".to_string(), "B".to_string())
        ]
    );
    assert_eq!(
        pairs(&titled),
        [
            ("A".to_string(), "First".to_string()),
            ("B".to_string(), "Second".to_string())
        ]
    );
}

#[test]
fn pending_call_debug_hides_arguments_and_state() {
    let pending: PendingToolCall = serde_json::from_value(json!({
        "server_name": "gmail",
        "tool_name": "send",
        "arguments": {"body": "private-body"},
        "request_state": "opaque-state",
        "requests": []
    }))
    .unwrap();
    let error = crate::McpError::InputRequired {
        pending: Box::new(pending),
    };

    let printed = format!("{error:?}");

    assert!(
        printed.contains("gmail") && printed.contains("send"),
        "{printed}"
    );
    assert!(!printed.contains("private-body"), "{printed}");
    assert!(!printed.contains("opaque-state"), "{printed}");
}
