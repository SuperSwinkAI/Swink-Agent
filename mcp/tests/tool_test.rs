//! Tool tests for MCP integration (T011, T012).

use crate::common;

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::json;
use swink_agent::AgentTool;
use swink_agent::{MAX_TOOL_NAME_LEN, TOOL_NAME_HASH_HEX_LEN};
use swink_agent_mcp::{McpTool, McpToolInfo};

/// T011: Create `McpTool` from discovered tool, verify `name()`, `description()`,
/// `parameters_schema()` return correct values from MCP server.
#[tokio::test]
async fn mcp_tool_exposes_correct_trait_methods() {
    let echo_tool_def = common::echo_tool_info().await;

    let mock_connection = create_mock_connection();

    let mcp_tool = McpTool::new(
        &echo_tool_def,
        None, // no prefix
        "test-server",
        false,
        mock_connection,
    );

    assert_eq!(mcp_tool.name(), "echo");
    assert_eq!(mcp_tool.label(), "echo");
    assert!(!mcp_tool.description().is_empty());
    assert!(mcp_tool.parameters_schema().is_object());
    assert!(!mcp_tool.requires_approval());
    assert_eq!(
        mcp_tool.metadata().unwrap().namespace.as_deref(),
        Some("test-server")
    );
}

/// Test that tool prefix is applied correctly.
#[tokio::test]
async fn mcp_tool_applies_prefix() {
    let echo_tool_def = common::echo_tool_info().await;

    let mock_connection = create_mock_connection();

    let mcp_tool = McpTool::new(
        &echo_tool_def,
        Some("fs"), // with prefix
        "test-server",
        true,
        mock_connection,
    );

    assert_eq!(mcp_tool.name(), "fs_echo");
    assert!(mcp_tool.requires_approval());
    assert_eq!(mcp_tool.original_name(), "echo");
}

#[tokio::test]
async fn mcp_tool_sanitizes_unsafe_name_without_prefix() {
    let mock_connection = create_mock_connection();
    let tool = mock_tool("read.file");

    let mcp_tool = McpTool::new(&tool, None, "test-server", false, mock_connection);

    assert_eq!(mcp_tool.name(), "read_file");
    assert_eq!(mcp_tool.original_name(), "read.file");
}

#[tokio::test]
async fn mcp_tool_truncates_long_prefixed_name_with_hash_suffix() {
    let mock_connection = create_mock_connection();
    let tool = mock_tool(&"b".repeat(80));

    let mcp_tool = McpTool::new(
        &tool,
        Some(&"a".repeat(40)),
        "test-server",
        false,
        mock_connection,
    );

    assert_eq!(mcp_tool.name().len(), MAX_TOOL_NAME_LEN);
    assert_eq!(
        mcp_tool
            .name()
            .rsplit_once('_')
            .expect("hash suffix")
            .1
            .len(),
        TOOL_NAME_HASH_HEX_LEN
    );
    assert_eq!(mcp_tool.original_name(), "b".repeat(80));
}

/// T012: Execute a tool call end-to-end, verify the call is forwarded to the
/// MCP server and the result is converted to `AgentToolResult`.
#[tokio::test]
async fn mcp_tool_executes_and_returns_result() {
    let conn = common::spawn_mock_connection("exec-test-server", None, vec![]).await;

    let agent_result = conn
        .call_tool("echo", serde_json::json!({"text": "hello world"}))
        .await
        .expect("echo call should succeed");

    assert!(!agent_result.is_error, "echo tool should not return error");
    assert!(!agent_result.content.is_empty(), "should have content");

    // Verify the content includes the echoed text.
    let text = swink_agent::ContentBlock::extract_text(&agent_result.content);
    assert!(
        text.contains("hello world"),
        "should echo back the input, got: {text}"
    );
}

/// Test that `approval_context` returns the params.
#[tokio::test]
async fn mcp_tool_approval_context_returns_params() {
    let echo_tool_def = common::echo_tool_info().await;

    let mock_connection = create_mock_connection();

    let mcp_tool = McpTool::new(&echo_tool_def, None, "test-server", true, mock_connection);

    let params = serde_json::json!({"text": "hello"});
    let context = mcp_tool.approval_context(&params);
    assert!(context.is_some());
    assert_eq!(context.unwrap(), params);
}

/// Helper to create a mock `McpConnection` for metadata-only tests.
fn create_mock_connection() -> Arc<swink_agent_mcp::McpConnection> {
    let config = swink_agent_mcp::McpServerConfig::new(
        "test-server",
        swink_agent_mcp::McpTransport::Stdio {
            command: "echo".into(),
            args: vec![],
            env: HashMap::default(),
        },
    )
    .with_requires_approval(false);

    Arc::new(swink_agent_mcp::McpConnection::disconnected(config))
}

fn mock_tool(name: &str) -> McpToolInfo {
    McpToolInfo::new(
        name,
        format!("Mock tool: {name}"),
        json!({
            "type": "object",
            "properties": {},
        }),
    )
}

/// Spec 046 T024: a paused call with no handler gives the model an error
/// result and gives the host an event carrying the pending call.
#[tokio::test]
async fn paused_call_without_handler_returns_error_result_and_emits_pending_event() {
    use swink_agent::{AgentEvent, ContentBlock, SessionState};
    use swink_agent_mcp::PendingToolCall;
    use tokio_util::sync::CancellationToken;

    let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel();
    let (connection, calls) = common::spawn_pause_connection("gmail", Some(event_tx)).await;
    let connection = Arc::new(connection);
    let info = connection
        .discovered_tools
        .iter()
        .find(|tool| tool.name == "send")
        .unwrap()
        .clone();
    let tool = McpTool::new(&info, None, "gmail", false, Arc::clone(&connection));

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tool.execute(
            "call-1",
            json!({"to": "dana@example.com"}),
            CancellationToken::new(),
            None,
            Arc::new(std::sync::RwLock::new(SessionState::default())),
            None,
        ),
    )
    .await
    .expect("a paused call must not block the turn");

    assert!(result.is_error);
    let ContentBlock::Text { text } = &result.content[0] else {
        panic!("expected text");
    };
    assert!(text.contains("waiting for a person"), "{text}");
    assert_eq!(calls.lock().unwrap().len(), 1);
    let from_details: PendingToolCall =
        serde_json::from_value(result.details["pending_tool_call"].clone()).unwrap();
    assert_eq!(from_details.request_state.as_deref(), Some("state-1"));

    let mut events = Vec::new();
    while let Ok(event) = event_rx.try_recv() {
        events.push(event);
    }
    let position = events
        .iter()
        .position(|event| matches!(event, AgentEvent::Custom(emission) if emission.name == "mcp_input_required"))
        .expect("pending event");
    let AgentEvent::Custom(emission) = &events[position] else {
        unreachable!();
    };
    let pending: PendingToolCall = serde_json::from_value(emission.payload.clone()).unwrap();
    assert_eq!(pending.server_name, "gmail");
    assert_eq!(pending.tool_name, "send");
    assert_eq!(pending.arguments, json!({"to": "dana@example.com"}));
    assert_eq!(pending.request_state.as_deref(), Some("state-1"));
    assert!(matches!(
        events.last(),
        Some(AgentEvent::McpToolCallCompleted { is_error: true, .. })
    ));
    assert!(events.len() > position + 1);
}
