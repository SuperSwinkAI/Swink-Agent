//! Form elicitation tests (spec 046: US1, US2, US3).

use crate::common;

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use swink_agent::{AgentTool, SessionState};
use swink_agent_mcp::{
    ElicitationHandler, ElicitationRequest, ElicitationResponse, McpError, McpTool,
    PendingToolCall, ToolCallOutcome,
};
use tokio_util::sync::CancellationToken;

type Reply = Box<dyn Fn(&ElicitationRequest) -> Result<ElicitationResponse, String> + Send + Sync>;

struct ScriptedHandler {
    seen: Mutex<Vec<ElicitationRequest>>,
    reply: Reply,
}

impl ScriptedHandler {
    fn new(
        reply: impl Fn(&ElicitationRequest) -> Result<ElicitationResponse, String>
        + Send
        + Sync
        + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            seen: Mutex::new(Vec::new()),
            reply: Box::new(reply),
        })
    }

    fn seen(&self) -> Vec<ElicitationRequest> {
        self.seen.lock().unwrap().clone()
    }
}

impl ElicitationHandler for ScriptedHandler {
    fn elicit(
        &self,
        request: ElicitationRequest,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<ElicitationResponse, String>> + Send + '_>> {
        let reply = (self.reply)(&request);
        self.seen.lock().unwrap().push(request);
        Box::pin(async move { reply })
    }
}

#[allow(clippy::unnecessary_wraps)]
fn accept_first(request: &ElicitationRequest) -> Result<ElicitationResponse, String> {
    let field = &request.fields[0];
    Ok(ElicitationResponse::Accept(
        std::iter::once((field.name.clone(), json!(field.choices[0].value))).collect(),
    ))
}

#[derive(Default)]
struct WaitingHandler {
    token: Mutex<Option<CancellationToken>>,
    started: tokio::sync::Notify,
}

impl ElicitationHandler for WaitingHandler {
    fn elicit(
        &self,
        _request: ElicitationRequest,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<ElicitationResponse, String>> + Send + '_>> {
        *self.token.lock().unwrap() = Some(cancel);
        self.started.notify_one();
        Box::pin(std::future::pending())
    }
}

fn recorded(calls: &common::RecordedCalls) -> Vec<(String, Value, Option<String>, Option<Value>)> {
    calls
        .lock()
        .unwrap()
        .iter()
        .map(|call| {
            (
                call.name.to_string(),
                serde_json::to_value(&call.arguments).unwrap(),
                call.request_state.clone(),
                call.input_responses
                    .as_ref()
                    .map(|responses| serde_json::to_value(responses).unwrap()),
            )
        })
        .collect()
}

fn text_of(result: &swink_agent::AgentToolResult) -> String {
    match &result.content[0] {
        swink_agent::ContentBlock::Text { text } => text.clone(),
        other => panic!("expected text, got {other:?}"),
    }
}

async fn execute(
    tool: &McpTool,
    params: Value,
    cancel: CancellationToken,
) -> swink_agent::AgentToolResult {
    tool.execute(
        "call-1",
        params,
        cancel,
        None,
        Arc::new(std::sync::RwLock::new(SessionState::default())),
        None,
    )
    .await
}

fn tool_for(connection: Arc<swink_agent_mcp::McpConnection>, name: &str) -> McpTool {
    let info = connection
        .discovered_tools
        .iter()
        .find(|tool| tool.name == name)
        .expect("tool discovered")
        .clone();
    McpTool::new(
        &info,
        None,
        &connection.config.name.clone(),
        false,
        connection,
    )
}

#[tokio::test]
async fn call_tool_once_returns_the_paused_call() {
    let (connection, calls) = common::spawn_pause_connection("gmail", None).await;

    let outcome = connection
        .call_tool_once("send", json!({"to": "dana@example.com"}))
        .await
        .unwrap();

    let ToolCallOutcome::InputRequired(pending) = outcome else {
        panic!("expected a paused call");
    };
    assert_eq!(pending.server_name, "gmail");
    assert_eq!(pending.tool_name, "send");
    assert_eq!(pending.arguments, json!({"to": "dana@example.com"}));
    assert_eq!(pending.request_state.as_deref(), Some("state-1"));
    assert_eq!(pending.requests.len(), 1);
    assert_eq!(pending.requests[0].key, "approval_choice");
    assert_eq!(pending.requests[0].message, "**Send** to dana@example.com");
    assert_eq!(recorded(&calls).len(), 1);
}

#[tokio::test]
async fn call_tool_once_completes_a_tool_that_needs_no_input() {
    let (connection, _calls) = common::spawn_pause_connection("gmail", None).await;

    let outcome = connection.call_tool_once("plain", json!({})).await.unwrap();

    let ToolCallOutcome::Complete(result) = outcome else {
        panic!("expected a completed call");
    };
    assert_eq!(text_of(&result), "plain");
}

#[tokio::test]
async fn non_form_input_request_is_unsupported() {
    let (connection, _calls) = common::spawn_pause_connection("gmail", None).await;

    let error = connection
        .call_tool_once("url", json!({}))
        .await
        .unwrap_err();

    assert!(
        matches!(&error, McpError::UnsupportedInputRequest { kind, .. } if *kind == "url elicitation"),
        "{error}"
    );
}

#[tokio::test]
async fn handler_answers_and_the_call_completes() {
    let (connection, calls) = common::spawn_pause_connection("gmail", None).await;
    let handler = ScriptedHandler::new(accept_first);
    let connection = connection.with_elicitation_handler(handler.clone());

    let result = connection
        .call_tool("send", json!({"to": "dana@example.com"}))
        .await
        .unwrap();

    assert_eq!(text_of(&result), "sent");
    let seen = handler.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].server_name, "gmail");
    assert_eq!(seen[0].tool_name, "send");
    assert_eq!(seen[0].message, "**Send** to dana@example.com");
    let field = &seen[0].fields[0];
    assert_eq!(
        field.title.as_deref(),
        Some("Allow Test Agent to use send?")
    );
    let choices: Vec<_> = field
        .choices
        .iter()
        .map(|choice| (choice.value.as_str(), choice.label.as_str()))
        .collect();
    assert_eq!(
        choices,
        [
            ("ALLOW_ONCE", "Allow once"),
            ("ALLOW_TOOL_ALWAYS", "Always allow this tool"),
            ("DENY_ONCE", "Don't allow")
        ]
    );

    let calls = recorded(&calls);
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[0],
        ("send".into(), json!({"to": "dana@example.com"}), None, None)
    );
    assert_eq!(
        calls[1],
        (
            "send".into(),
            json!({"to": "dana@example.com"}),
            Some("state-1".into()),
            Some(json!({"approval_choice": {
                "action": "accept",
                "content": {"approval_choice": "ALLOW_ONCE"}
            }}))
        )
    );
}

#[tokio::test]
async fn two_forms_are_answered_together() {
    let (connection, calls) = common::spawn_pause_connection("gmail", None).await;
    let handler = ScriptedHandler::new(accept_first);
    let connection = connection.with_elicitation_handler(handler.clone());

    let result = connection.call_tool("two_forms", json!({})).await.unwrap();

    assert_eq!(text_of(&result), "both");
    let mut keys: Vec<_> = handler
        .seen()
        .into_iter()
        .map(|request| request.key)
        .collect();
    keys.sort();
    assert_eq!(keys, ["a", "b"]);
    let calls = recorded(&calls);
    assert_eq!(calls.len(), 2);
    let responses = calls[1].3.as_ref().unwrap();
    assert_eq!(responses["a"]["action"], "accept");
    assert_eq!(responses["b"]["action"], "accept");
}

#[tokio::test]
async fn state_only_round_is_retried_without_the_handler() {
    let (connection, calls) = common::spawn_pause_connection("gmail", None).await;
    let handler = ScriptedHandler::new(accept_first);
    let connection = connection.with_elicitation_handler(handler.clone());

    let result = connection.call_tool("state_only", json!({})).await.unwrap();

    assert_eq!(text_of(&result), "after state");
    assert!(handler.seen().is_empty());
    let calls = recorded(&calls);
    assert_eq!(calls[1].2.as_deref(), Some("only-state"));
    assert_eq!(calls[1].3, None);
}

#[tokio::test]
async fn endless_input_rounds_are_bounded() {
    let (connection, _calls) = common::spawn_pause_connection("gmail", None).await;
    let handler = ScriptedHandler::new(accept_first);
    let connection = connection.with_elicitation_handler(handler.clone());

    let error = connection
        .call_tool("forever", json!({}))
        .await
        .unwrap_err();

    assert!(
        matches!(error, McpError::InputRoundsExceeded { max_rounds: 10, .. }),
        "{error}"
    );
    assert_eq!(handler.seen().len(), 10);
}

#[tokio::test]
async fn without_a_handler_the_library_never_answers() {
    let (connection, calls) = common::spawn_pause_connection("gmail", None).await;

    let error = connection.call_tool("send", json!({})).await.unwrap_err();

    let McpError::InputRequired { pending } = error else {
        panic!("expected InputRequired");
    };
    assert_eq!(pending.tool_name, "send");
    let calls = recorded(&calls);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].3, None);
}

#[tokio::test]
async fn handler_error_ends_the_call_and_sends_nothing() {
    let (connection, calls) = common::spawn_pause_connection("gmail", None).await;
    let connection = connection
        .with_elicitation_handler(ScriptedHandler::new(|_| Err("dialog crashed".to_string())));

    let error = connection.call_tool("send", json!({})).await.unwrap_err();

    assert!(
        matches!(&error, McpError::ToolCallFailed { reason, .. } if reason.contains("dialog crashed")),
        "{error}"
    );
    assert_eq!(recorded(&calls).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn waiting_for_a_person_has_no_time_limit() {
    let (connection, _calls) = common::spawn_pause_connection("gmail", None).await;
    let handler = Arc::new(WaitingHandler::default());
    let connection = Arc::new(connection.with_elicitation_handler(handler.clone()));

    let call = tokio::spawn({
        let connection = Arc::clone(&connection);
        async move { connection.call_tool("send", json!({})).await }
    });
    handler.started.notified().await;
    tokio::time::sleep(Duration::from_secs(600)).await;

    assert!(!call.is_finished());
    call.abort();
}

#[tokio::test]
async fn cancelling_the_tool_call_ends_the_wait_and_tells_the_handler() {
    let (connection, _calls) = common::spawn_pause_connection("gmail", None).await;
    let handler = Arc::new(WaitingHandler::default());
    let connection = Arc::new(connection.with_elicitation_handler(handler.clone()));
    let tool = Arc::new(tool_for(Arc::clone(&connection), "send"));
    let cancel = CancellationToken::new();

    let call = tokio::spawn({
        let tool = Arc::clone(&tool);
        let cancel = cancel.clone();
        async move { execute(&tool, json!({}), cancel).await }
    });
    handler.started.notified().await;
    cancel.cancel();

    let result = tokio::time::timeout(Duration::from_secs(1), call)
        .await
        .expect("cancellation should end the call within a second")
        .unwrap();
    assert!(result.is_error);
    assert!(text_of(&result).contains("cancelled"));
    let token = handler
        .token
        .lock()
        .unwrap()
        .clone()
        .expect("handler token");
    assert!(token.is_cancelled());
}

#[tokio::test]
async fn handler_decline_and_cancel_yield_declined_whatever_the_server_replies() {
    for response in [ElicitationResponse::Decline, ElicitationResponse::Cancel] {
        let (connection, calls) = common::spawn_pause_connection("gmail", None).await;
        let expected = serde_json::to_value(&response).unwrap();
        let connection = connection
            .with_elicitation_handler(ScriptedHandler::new(move |_| Ok(response.clone())));

        let error = connection.call_tool("send", json!({})).await.unwrap_err();

        assert!(
            matches!(&error, McpError::ElicitationDeclined { server, tool } if server == "gmail" && tool == "send"),
            "{error}"
        );
        let calls = recorded(&calls);
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].3.as_ref().unwrap()["approval_choice"], expected);
    }
}

#[tokio::test]
async fn resume_with_a_decline_yields_declined() {
    let (connection, calls) = common::spawn_pause_connection("gmail", None).await;
    let ToolCallOutcome::InputRequired(pending) =
        connection.call_tool_once("send", json!({})).await.unwrap()
    else {
        panic!("expected a paused call");
    };

    let error = connection
        .resume_tool_call(
            &pending,
            HashMap::from([("approval_choice".to_string(), ElicitationResponse::Decline)]),
        )
        .await
        .unwrap_err();

    assert!(
        matches!(error, McpError::ElicitationDeclined { .. }),
        "{error}"
    );
    assert_eq!(recorded(&calls).len(), 2);
}

#[tokio::test]
async fn server_results_are_classified() {
    let (connection, _calls) = common::spawn_pause_connection("gmail", None).await;

    let policy = connection.call_tool("policy", json!({})).await.unwrap_err();
    assert!(
        matches!(&policy, McpError::PolicyBlocked { message, meta, .. }
            if message.contains("administrator")
                && meta["google.com/error"]["status"] == "FAILED_PRECONDITION"),
        "{policy}"
    );

    let denied = connection.call_tool("denied", json!({})).await.unwrap();
    assert!(denied.is_error);
    assert!(text_of(&denied).contains("declined"));

    let missing = connection
        .call_tool("missing_cap", json!({}))
        .await
        .unwrap_err();
    assert!(
        matches!(&missing, McpError::MissingClientCapability { message, data, .. }
            if message.contains("user confirmation")
                && data.as_ref().unwrap()["requiredCapabilities"]["elicitation"]["form"].is_object()),
        "{missing}"
    );

    let plain = connection
        .call_tool("plain_error", json!({}))
        .await
        .unwrap();
    assert!(plain.is_error);
    assert_eq!(text_of(&plain), "boom");
}

#[tokio::test]
async fn refusals_reach_the_model_as_error_results_that_name_the_outcome() {
    let (connection, _calls) = common::spawn_pause_connection("gmail", None).await;
    let connection = Arc::new(connection);

    let policy = execute(
        &tool_for(Arc::clone(&connection), "policy"),
        json!({}),
        CancellationToken::new(),
    )
    .await;
    assert!(policy.is_error);
    assert!(
        text_of(&policy).contains("blocked by policy"),
        "{}",
        text_of(&policy)
    );

    let missing = execute(
        &tool_for(Arc::clone(&connection), "missing_cap"),
        json!({}),
        CancellationToken::new(),
    )
    .await;
    assert!(missing.is_error);
    assert!(
        text_of(&missing).contains("client capability")
            && text_of(&missing).contains("user confirmation"),
        "{}",
        text_of(&missing)
    );
}

#[tokio::test]
async fn pending_call_survives_storage_and_resumes_on_a_new_connection() {
    let server = common::PauseServer::default();
    let calls = Arc::clone(&server.calls);
    let first = swink_agent_mcp::McpConnection::from_service(
        common::pause_config("gmail"),
        common::pause_service(server.clone()).await,
        None,
    )
    .await
    .unwrap();
    let ToolCallOutcome::InputRequired(pending) = first
        .call_tool_once("send", json!({"to": "dana@example.com", "n": [1, 2]}))
        .await
        .unwrap()
    else {
        panic!("expected a paused call");
    };
    let stored = serde_json::to_string(&pending).unwrap();
    first.shutdown().await;

    let second = swink_agent_mcp::McpConnection::from_service(
        common::pause_config("gmail"),
        common::pause_service(server).await,
        None,
    )
    .await
    .unwrap();
    let restored: PendingToolCall = serde_json::from_str(&stored).unwrap();
    let key = restored.requests[0].key.clone();
    let field = restored.requests[0].fields[0].name.clone();
    let answer =
        ElicitationResponse::Accept(std::iter::once((field, json!("ALLOW_ONCE"))).collect());

    let outcome = second
        .resume_tool_call(&restored, HashMap::from([(key, answer)]))
        .await
        .unwrap();

    let ToolCallOutcome::Complete(result) = outcome else {
        panic!("expected completion");
    };
    assert_eq!(text_of(&result), "sent");
    let calls = recorded(&calls);
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].0, "send");
    assert_eq!(calls[1].1, json!({"to": "dana@example.com", "n": [1, 2]}));
    assert_eq!(calls[1].1, calls[0].1);
    assert_eq!(calls[1].2.as_deref(), Some("state-1"));
}

#[tokio::test]
async fn resume_on_another_server_is_refused_before_sending() {
    let (gmail, _gmail_calls) = common::spawn_pause_connection("gmail", None).await;
    let (drive, drive_calls) = common::spawn_pause_connection("drive", None).await;
    let ToolCallOutcome::InputRequired(pending) =
        gmail.call_tool_once("send", json!({})).await.unwrap()
    else {
        panic!("expected a paused call");
    };

    let error = drive
        .resume_tool_call(
            &pending,
            HashMap::from([("approval_choice".to_string(), ElicitationResponse::Decline)]),
        )
        .await
        .unwrap_err();

    assert!(
        matches!(&error, McpError::ToolCallFailed { reason, .. } if reason.contains("gmail")),
        "{error}"
    );
    assert!(recorded(&drive_calls).is_empty());
}

#[tokio::test]
async fn resume_without_a_response_for_a_form_is_refused_before_sending() {
    let (connection, calls) = common::spawn_pause_connection("gmail", None).await;
    let ToolCallOutcome::InputRequired(pending) =
        connection.call_tool_once("send", json!({})).await.unwrap()
    else {
        panic!("expected a paused call");
    };

    let error = connection
        .resume_tool_call(&pending, HashMap::new())
        .await
        .unwrap_err();

    assert!(
        matches!(&error, McpError::ToolCallFailed { reason, .. } if reason.contains("approval_choice")),
        "{error}"
    );
    assert_eq!(recorded(&calls).len(), 1);
}

#[tokio::test]
async fn rejected_state_is_an_error_and_a_fresh_call_works() {
    let (connection, _calls) = common::spawn_pause_connection("gmail", None).await;
    let stale: PendingToolCall = serde_json::from_value(json!({
        "server_name": "gmail",
        "tool_name": "send",
        "arguments": {},
        "request_state": "expired-state",
        "requests": []
    }))
    .unwrap();

    let error = connection
        .resume_tool_call(&stale, HashMap::new())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("no longer valid"), "{error}");

    let outcome = connection.call_tool_once("send", json!({})).await.unwrap();
    assert!(matches!(outcome, ToolCallOutcome::InputRequired(_)));
}

#[tokio::test]
async fn state_only_round_is_retried_without_any_handler() {
    let (connection, calls) = common::spawn_pause_connection("gmail", None).await;

    let result = connection.call_tool("state_only", json!({})).await.unwrap();

    assert_eq!(text_of(&result), "after state");
    assert_eq!(recorded(&calls).len(), 2);
}

#[tokio::test]
async fn a_decline_is_reported_as_declined_when_the_server_rejects_the_retry() {
    let (connection, calls) = common::spawn_pause_connection("gmail", None).await;
    let connection = connection
        .with_elicitation_handler(ScriptedHandler::new(|_| Ok(ElicitationResponse::Decline)));

    let error = connection
        .call_tool("reject_retry", json!({}))
        .await
        .unwrap_err();

    assert!(
        matches!(error, McpError::ElicitationDeclined { .. }),
        "{error}"
    );
    assert_eq!(recorded(&calls).len(), 2);
}

#[tokio::test]
async fn the_first_decline_ends_the_round_without_asking_further_forms() {
    let (connection, calls) = common::spawn_pause_connection("gmail", None).await;
    let handler = ScriptedHandler::new(|_| Ok(ElicitationResponse::Decline));
    let connection = connection.with_elicitation_handler(handler.clone());

    let error = connection
        .call_tool("two_forms", json!({}))
        .await
        .unwrap_err();

    assert!(
        matches!(error, McpError::ElicitationDeclined { .. }),
        "{error}"
    );
    assert_eq!(handler.seen().len(), 1);
    let calls = recorded(&calls);
    let responses = calls[1].3.as_ref().unwrap().as_object().unwrap().clone();
    assert_eq!(responses.len(), 1);
    assert_eq!(responses[&handler.seen()[0].key]["action"], "decline");
}

#[tokio::test]
async fn resume_sends_only_the_responses_the_server_asked_for() {
    let (connection, calls) = common::spawn_pause_connection("gmail", None).await;
    let ToolCallOutcome::InputRequired(pending) =
        connection.call_tool_once("send", json!({})).await.unwrap()
    else {
        panic!("expected a paused call");
    };
    let accept = || {
        ElicitationResponse::Accept(
            std::iter::once(("approval_choice".to_string(), json!("ALLOW_ONCE"))).collect(),
        )
    };

    connection
        .resume_tool_call(
            &pending,
            HashMap::from([
                ("approval_choice".to_string(), accept()),
                ("not_asked".to_string(), accept()),
            ]),
        )
        .await
        .unwrap();

    let calls = recorded(&calls);
    let responses = calls[1].3.as_ref().unwrap().as_object().unwrap();
    assert_eq!(responses.keys().collect::<Vec<_>>(), ["approval_choice"]);
}
