//! Form elicitation: a server pauses a tool call until a person answers a form.
//!
//! The library never answers a form itself. A host either supplies an
//! [`ElicitationHandler`] that is awaited inside the tool call, or receives a
//! [`PendingToolCall`] and resumes it later.

use std::future::Future;
use std::pin::Pin;

use rmcp::model::{ElicitRequestParams, InputRequest, InputRequiredResult};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use swink_agent::AgentToolResult;
use tokio_util::sync::CancellationToken;

/// One allowed value of an [`ElicitationField`].
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElicitationChoice {
    /// The value to send back to the server.
    pub value: String,
    /// The label to show a person; the value itself when the server sent none.
    pub label: String,
}

/// One field of an [`ElicitationRequest`].
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElicitationField {
    /// Property name; the key of this field's value in an accepted response.
    pub name: String,
    /// The question shown to the person.
    pub title: Option<String>,
    /// Whether the server requires a value.
    pub required: bool,
    /// Allowed values in the server's order; empty for a free-form field.
    /// For a multi-select field (schema type `array`) these are the values
    /// the answer array may contain.
    pub choices: Vec<ElicitationChoice>,
}

/// One form a server wants a person to fill in before it runs a tool.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElicitationRequest {
    /// The server's key for this form; responses are keyed by it.
    pub key: String,
    /// Configured name of the server that asked.
    pub server_name: String,
    /// Tool name as the server knows it.
    pub tool_name: String,
    /// The server's message, usually Markdown.
    pub message: String,
    /// The form's fields.
    pub fields: Vec<ElicitationField>,
    /// The server's schema for the form, unchanged.
    pub schema: Value,
    /// The `_meta` of the result that carried this form, unchanged. Same
    /// value as [`PendingToolCall::meta`], repeated for handlers.
    #[serde(default)]
    pub result_meta: Option<Value>,
}

/// A person's answer to an [`ElicitationRequest`].
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", content = "content", rename_all = "snake_case")]
pub enum ElicitationResponse {
    /// The person answered; field name to chosen value.
    Accept(Map<String, Value>),
    /// The person said no.
    Decline,
    /// The person dismissed the form.
    Cancel,
}

/// Host callback that shows a form to a person and returns their answer.
///
/// The handler gets only the form. A host that needs its own context for each
/// call, or a timeout for each round, uses
/// [`McpConnection::call_tool_once`](crate::McpConnection::call_tool_once) and
/// [`McpConnection::resume_tool_call`](crate::McpConnection::resume_tool_call)
/// instead.
pub trait ElicitationHandler: Send + Sync {
    /// Answer `request`.
    ///
    /// May take arbitrarily long; no timeout is applied. `cancel` is the tool
    /// call's cancellation token. An `Err` ends the tool call with that
    /// message and sends nothing to the server.
    fn elicit(
        &self,
        request: ElicitationRequest,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<ElicitationResponse, String>> + Send + '_>>;
}

/// A tool call the server paused until a person answers.
///
/// Serializable, so a host can store it and resume after a restart. It
/// describes the action and should be treated as sensitive. `request_state`
/// is the server's opaque value and must not be changed.
///
/// `Debug` output leaves out the arguments and the server state.
#[non_exhaustive]
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingToolCall {
    /// Configured name of the server; a resume is refused on any other.
    pub server_name: String,
    /// Tool name as the server knows it.
    pub tool_name: String,
    /// The original arguments, resent unchanged on resume.
    pub arguments: Value,
    /// The server's opaque state for this call.
    pub request_state: Option<String>,
    /// The forms to answer.
    pub requests: Vec<ElicitationRequest>,
    /// The `_meta` of the server's result, unchanged.
    #[serde(default)]
    pub meta: Option<Value>,
}

impl std::fmt::Debug for PendingToolCall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let keys: Vec<&str> = self
            .requests
            .iter()
            .map(|request| request.key.as_str())
            .collect();
        f.debug_struct("PendingToolCall")
            .field("server_name", &self.server_name)
            .field("tool_name", &self.tool_name)
            .field("requests", &keys)
            .finish_non_exhaustive()
    }
}

/// Result of one round of a tool call.
#[non_exhaustive]
#[derive(Debug, Clone)]
pub enum ToolCallOutcome {
    /// The tool ran.
    Complete(AgentToolResult),
    /// The server paused the call for input.
    InputRequired(PendingToolCall),
}

pub(crate) fn pending_from_rmcp(
    server_name: &str,
    tool_name: &str,
    arguments: Value,
    result: InputRequiredResult,
) -> Result<PendingToolCall, &'static str> {
    let meta = result.meta.and_then(|meta| serde_json::to_value(meta).ok());
    let mut requests = Vec::new();
    for (key, request) in result.input_requests.unwrap_or_default() {
        let (message, schema) = match request {
            InputRequest::Elicitation(request) => match request.params {
                ElicitRequestParams::FormElicitationParams {
                    message,
                    requested_schema,
                    ..
                } => (
                    message,
                    serde_json::to_value(requested_schema).unwrap_or(Value::Null),
                ),
                _ => return Err("url elicitation"),
            },
            InputRequest::CreateMessage(_) => return Err("sampling"),
            InputRequest::ListRoots(_) => return Err("roots"),
            _ => return Err("unknown"),
        };
        requests.push(ElicitationRequest {
            key,
            server_name: server_name.to_string(),
            tool_name: tool_name.to_string(),
            message,
            fields: fields_of(&schema),
            schema,
            result_meta: meta.clone(),
        });
    }
    Ok(PendingToolCall {
        server_name: server_name.to_string(),
        tool_name: tool_name.to_string(),
        arguments,
        request_state: result.request_state,
        requests,
        meta,
    })
}

fn fields_of(schema: &Value) -> Vec<ElicitationField> {
    let required: Vec<&str> = schema["required"]
        .as_array()
        .map(|names| names.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    schema["properties"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, property)| ElicitationField {
            name: name.clone(),
            title: property["title"].as_str().map(str::to_owned),
            required: required.contains(&name.as_str()),
            choices: choices_of(property),
        })
        .collect()
}

fn choices_of(property: &Value) -> Vec<ElicitationChoice> {
    let property = if property["items"].is_object() {
        &property["items"]
    } else {
        property
    };
    if let Some(values) = property["enum"].as_array() {
        let labels = property["enumNames"].as_array();
        return values
            .iter()
            .filter_map(Value::as_str)
            .enumerate()
            .map(|(index, value)| ElicitationChoice {
                value: value.to_string(),
                label: labels
                    .and_then(|labels| labels.get(index))
                    .and_then(Value::as_str)
                    .unwrap_or(value)
                    .to_string(),
            })
            .collect();
    }
    property["oneOf"]
        .as_array()
        .or_else(|| property["anyOf"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|option| {
            let value = option["const"].as_str()?;
            Some(ElicitationChoice {
                value: value.to_string(),
                label: option["title"].as_str().unwrap_or(value).to_string(),
            })
        })
        .collect()
}

#[cfg(test)]
#[path = "elicitation_tests.rs"]
mod tests;
