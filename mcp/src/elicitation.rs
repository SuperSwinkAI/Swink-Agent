//! Host-answered MCP form elicitation.
//!
//! A server asks for user input either with a server-to-client
//! `elicitation/create` request or, on protocol `2026-07-28`, with an
//! `input_required` result to `tools/call`. Both reach the
//! [`McpElicitationHandler`] registered with
//! [`McpServerConfig::with_elicitation_handler`](crate::McpServerConfig::with_elicitation_handler).

use std::collections::BTreeMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use rmcp::ClientHandler;
use rmcp::model::ProtocolVersion;
use rmcp::model::{
    ClientConfig, ElicitRequestParams, ElicitResult, ElicitationAction, ElicitationCapability,
    ErrorData, FormElicitationCapability, InputRequest, InputRequiredResult,
};
use rmcp::service::{
    ClientInitializeError, ClientLifecycleMode, ClientServiceExt, RequestContext, RoleClient,
    RunningService, ServiceExt,
};
use rmcp::transport::IntoTransport;
use serde_json::Value;

/// A form elicitation from an MCP server, waiting for a person's answer.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub struct McpElicitation {
    /// Name of the configured server that asked.
    pub server: String,
    /// The tool call that asked, when the request arrived as an
    /// `input_required` result. `None` for a server-to-client
    /// `elicitation/create` request.
    pub tool: Option<String>,
    /// Text to show the person.
    pub message: String,
    /// JSON Schema of the answer the server expects.
    pub requested_schema: Value,
}

/// A person's answer to an [`McpElicitation`].
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub enum McpElicitationResponse {
    /// The person submitted the form; the value must match the requested schema.
    Accept(Value),
    /// The person explicitly declined.
    Decline,
    /// The person dismissed the request without choosing.
    Cancel,
}

/// Future returned by [`McpElicitationHandler::elicit`].
pub type McpElicitationFuture<'a> =
    Pin<Box<dyn Future<Output = McpElicitationResponse> + Send + 'a>>;

/// Host callback that answers MCP form elicitations.
///
/// The future may take as long as the person needs: no call timeout applies.
/// Dropping it, for example when the tool call's cancellation token fires,
/// abandons the request. The library never answers on its own.
pub trait McpElicitationHandler: Send + Sync {
    /// Show `request` to a person and return their answer.
    fn elicit(&self, request: McpElicitation) -> McpElicitationFuture<'_>;
}

/// An `input_required` result the caller must answer before the call can finish.
///
/// Resend it with [`McpConnection::call_tool_with_input`](crate::McpConnection::call_tool_with_input),
/// using the same tool name and arguments.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq)]
pub struct McpInputRequired {
    /// Opaque server state to send back unchanged.
    pub request_state: Option<String>,
    /// Form elicitations to answer, keyed by the server's request key.
    pub elicitations: BTreeMap<String, McpElicitation>,
}

#[derive(Clone)]
pub(crate) struct ElicitationHandlerSlot(pub(crate) Arc<dyn McpElicitationHandler>);

impl std::panic::UnwindSafe for ElicitationHandlerSlot {}
impl std::panic::RefUnwindSafe for ElicitationHandlerSlot {}

impl fmt::Debug for ElicitationHandlerSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("McpElicitationHandler")
    }
}

pub(crate) struct SwinkClient {
    info: ClientConfig,
    server: String,
    handler: Option<Arc<dyn McpElicitationHandler>>,
}

impl SwinkClient {
    pub(crate) fn new(
        mut info: ClientConfig,
        server: &str,
        handler: Option<Arc<dyn McpElicitationHandler>>,
    ) -> Self {
        if handler.is_some() {
            info.capabilities.elicitation =
                Some(ElicitationCapability::new().with_form(FormElicitationCapability::new()));
        }
        Self {
            info,
            server: server.to_string(),
            handler,
        }
    }

    pub(crate) async fn serve_client<T, E, A>(
        self,
        transport: T,
    ) -> Result<RunningService<RoleClient, Self>, ClientInitializeError>
    where
        T: IntoTransport<RoleClient, E, A>,
        E: std::error::Error + Send + Sync + 'static,
    {
        if self.handler.is_none() {
            return self.serve(transport).await;
        }
        self.serve_with_lifecycle(
            transport,
            ClientLifecycleMode::Auto {
                preferred_versions: vec![ProtocolVersion::LATEST],
                legacy_version: Some(ProtocolVersion::LATEST_WITH_INITIALIZE),
            },
        )
        .await
    }
}

impl ClientHandler for SwinkClient {
    async fn create_elicitation(
        &self,
        request: ElicitRequestParams,
        _context: RequestContext<RoleClient>,
    ) -> Result<ElicitResult, ErrorData> {
        let response = match (&self.handler, form_elicitation(&self.server, None, request)) {
            (Some(handler), Some(elicitation)) => handler.elicit(elicitation).await,
            _ => McpElicitationResponse::Decline,
        };
        Ok(elicit_result(response))
    }

    fn get_info(&self) -> ClientConfig {
        self.info.clone()
    }
}

fn form_elicitation(
    server: &str,
    tool: Option<&str>,
    request: ElicitRequestParams,
) -> Option<McpElicitation> {
    match request {
        ElicitRequestParams::FormElicitationParams {
            message,
            requested_schema,
            ..
        } => Some(McpElicitation {
            server: server.to_string(),
            tool: tool.map(str::to_string),
            message,
            requested_schema: serde_json::to_value(requested_schema).unwrap_or(Value::Null),
        }),
        _ => None,
    }
}

pub(crate) fn elicit_result(response: McpElicitationResponse) -> ElicitResult {
    match response {
        McpElicitationResponse::Accept(content) => {
            ElicitResult::new(ElicitationAction::Accept).with_content(content)
        }
        McpElicitationResponse::Decline => ElicitResult::new(ElicitationAction::Decline),
        McpElicitationResponse::Cancel => ElicitResult::new(ElicitationAction::Cancel),
    }
}

pub(crate) fn input_required(
    server: &str,
    tool: &str,
    result: InputRequiredResult,
) -> (McpInputRequired, bool) {
    let mut only_forms = true;
    let elicitations = result
        .input_requests
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(key, request)| {
            let elicitation = match request {
                InputRequest::Elicitation(request) => {
                    form_elicitation(server, Some(tool), request.params)
                }
                _ => None,
            };
            only_forms &= elicitation.is_some();
            elicitation.map(|elicitation| (key, elicitation))
        })
        .collect::<BTreeMap<_, _>>();
    let answerable = only_forms && !elicitations.is_empty();
    (
        McpInputRequired {
            request_state: result.request_state,
            elicitations,
        },
        answerable,
    )
}
