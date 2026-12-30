//! Tests for `convert`.
#![cfg(test)]

use rmcp::model::{CallToolResult, ContentBlock as McpContentBlock};
use swink_agent::ContentBlock;

use super::{call_result_to_agent_result, content_to_block};

#[test]
fn text_content_conversion() {
    let content = McpContentBlock::text("hello world");
    let block = content_to_block(&content);
    match block {
        ContentBlock::Text { text } => assert_eq!(text, "hello world"),
        other => panic!("expected Text, got {other:?}"),
    }
}

#[test]
fn image_content_conversion() {
    let content = McpContentBlock::image("aW1hZ2VkYXRh", "image/png");
    let block = content_to_block(&content);
    match block {
        ContentBlock::Image { source } => match source {
            swink_agent::ImageSource::Base64 { data, media_type } => {
                assert_eq!(data, "aW1hZ2VkYXRh");
                assert_eq!(media_type, "image/png");
            }
            other => panic!("expected Base64 image source, got {other:?}"),
        },
        other => panic!("expected Image, got {other:?}"),
    }
}

#[test]
fn error_result_conversion() {
    let result = {
        let mut r = CallToolResult::default();
        r.content = vec![McpContentBlock::text("something went wrong")];
        r.is_error = Some(true);
        r
    };
    let agent_result = call_result_to_agent_result(&result);
    assert!(agent_result.is_error);
    assert_eq!(agent_result.content.len(), 1);
    match &agent_result.content[0] {
        ContentBlock::Text { text } => assert_eq!(text, "something went wrong"),
        other => panic!("expected Text, got {other:?}"),
    }
}

#[test]
fn empty_content_handling() {
    let result = {
        let mut r = CallToolResult::default();
        r.content = vec![];
        r.is_error = Some(false);
        r
    };
    let agent_result = call_result_to_agent_result(&result);
    assert!(!agent_result.is_error);
    assert_eq!(agent_result.content.len(), 1);
    match &agent_result.content[0] {
        ContentBlock::Text { text } => assert_eq!(text, ""),
        other => panic!("expected Text, got {other:?}"),
    }
}

#[test]
fn empty_error_content_handling() {
    let result = {
        let mut r = CallToolResult::default();
        r.content = vec![];
        r.is_error = Some(true);
        r
    };
    let agent_result = call_result_to_agent_result(&result);
    assert!(agent_result.is_error);
}

#[test]
fn success_result_conversion() {
    let result = {
        let mut r = CallToolResult::default();
        r.content = vec![McpContentBlock::text("success output")];
        r.is_error = Some(false);
        r
    };
    let agent_result = call_result_to_agent_result(&result);
    assert!(!agent_result.is_error);
    assert_eq!(agent_result.content.len(), 1);
}

#[test]
fn resource_content_fallback() {
    let content = McpContentBlock::embedded_text("file:///tmp/test.txt", "file content here");
    let block = content_to_block(&content);
    match block {
        ContentBlock::Text { text } => {
            assert!(text.contains("file:///tmp/test.txt"));
            assert!(text.contains("file content here"));
        }
        other => panic!("expected Text fallback for resource, got {other:?}"),
    }
}

fn result_from(json: serde_json::Value) -> CallToolResult {
    serde_json::from_value(json).unwrap()
}

#[test]
fn structured_content_is_kept_in_details_beside_content() {
    let result = call_result_to_agent_result(&result_from(serde_json::json!({
        "content": [{"type": "text", "text": "hello"}],
        "structuredContent": {"email": "a@example.com"}
    })));

    assert_eq!(result.content.len(), 1);
    assert!(matches!(&result.content[0], ContentBlock::Text { text } if text == "hello"));
    assert_eq!(
        result.details,
        serde_json::json!({"structured_content": {"email": "a@example.com"}})
    );
}

#[test]
fn structured_content_without_content_becomes_text_for_the_model() {
    let result = call_result_to_agent_result(&result_from(serde_json::json!({
        "content": [],
        "structuredContent": {"email": "a@example.com"}
    })));

    assert!(!result.is_error);
    match &result.content[..] {
        [ContentBlock::Text { text }] => {
            let parsed: serde_json::Value = serde_json::from_str(text).unwrap();
            assert_eq!(parsed, serde_json::json!({"email": "a@example.com"}));
        }
        other => panic!("expected one text block, got {other:?}"),
    }
    assert_eq!(
        result.details["structured_content"],
        serde_json::json!({"email": "a@example.com"})
    );
}

#[test]
fn result_meta_is_kept_in_details() {
    let result = call_result_to_agent_result(&result_from(serde_json::json!({
        "content": [{"type": "text", "text": "x"}],
        "_meta": {"google.com/error": {"code": 400}}
    })));

    assert_eq!(
        result.details,
        serde_json::json!({"meta": {"google.com/error": {"code": 400}}})
    );
}

#[test]
fn result_without_structured_content_or_meta_has_null_details() {
    let result = call_result_to_agent_result(&result_from(serde_json::json!({
        "content": [{"type": "text", "text": "x"}]
    })));

    assert!(result.details.is_null());
}

#[test]
fn null_structured_content_without_content_adds_no_text_block() {
    let result = call_result_to_agent_result(&result_from(serde_json::json!({
        "content": [],
        "structuredContent": null
    })));

    assert!(matches!(&result.content[..], [ContentBlock::Text { text }] if text.is_empty()));
}
