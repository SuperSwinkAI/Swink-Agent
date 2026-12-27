//! MCP server connection management.
//!
//! Wraps an `rmcp` client session, handling tool discovery and providing
//! access to the peer for tool call forwarding. A background monitor task
//! awaits the service lifecycle and emits a disconnect event when the
//! underlying service stops running.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use reqwest::header::{HeaderName, HeaderValue};
use rmcp::model::{CallToolRequestParams, CallToolResponse, ClientConfig, Implementation};
use rmcp::service::{Peer, QuitReason, RoleClient, RunningService, Service};
use rmcp::transport::TokioChildProcess;
use rmcp::transport::streamable_http_client::{
    StreamableHttpClient, StreamableHttpClientTransport, StreamableHttpClientTransportConfig,
    StreamableHttpError, StreamableHttpPostResponse,
};
use serde_json::Value;
use sse_stream::{Error as SseError, Sse};
use swink_agent::{
    AgentEvent, AgentToolResult, CredentialError, CredentialResolver, CredentialType,
    ResolvedCredential,
};
use tokio::sync::mpsc::UnboundedSender;
use tokio::task::JoinHandle;
use tracing::{info, warn};

use crate::config::{McpServerConfig, McpTransport, SseBearerAuth};
use crate::convert;
use crate::elicitation::{
    McpElicitationHandler, McpElicitationResponse, SwinkClient, elicit_result, input_required,
};
use crate::error::McpError;
use crate::tool_info::McpToolInfo;

const MAX_INPUT_ROUNDS: usize = rmcp::model::DEFAULT_MRTR_MAX_ROUNDS;

type ServiceWaiting = BoxFuture<'static, Result<QuitReason, tokio::task::JoinError>>;

/// Opaque handle around a pre-established MCP client service.
///
/// Wraps an `rmcp` `RunningService` so [`McpConnection::from_service`] and the
/// rest of the crate's public API stay free of `rmcp` types.
pub struct McpServiceHandle {
    peer: Peer<RoleClient>,
    waiting: Mutex<ServiceWaiting>,
}

impl McpServiceHandle {
    /// Wrap a pre-established `rmcp` client service.
    ///
    /// **Stability note:** this constructor is the crate's single deliberate
    /// `rmcp` seam. It must accept `rmcp::service::RunningService` because
    /// externally managed transports and in-process test servers are `rmcp`
    /// services by construction — there is no owned representation to convert
    /// from. This one signature may change with `rmcp` major version bumps
    /// without a swink-agent-mcp major bump; every other public signature in
    /// this crate uses owned types and is insulated.
    ///
    /// Any client handler type is accepted, so a host can serve its own
    /// `rmcp::ClientHandler` (for example one that declares elicitation and
    /// a `2026-07-28` lifecycle) and still use this crate's tool wrappers.
    #[must_use]
    pub fn from_rmcp<S: Service<RoleClient>>(service: RunningService<RoleClient, S>) -> Self {
        Self {
            peer: service.peer().clone(),
            waiting: Mutex::new(Box::pin(service.waiting())),
        }
    }
}

impl std::fmt::Debug for McpServiceHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpServiceHandle").finish_non_exhaustive()
    }
}

/// Status of an MCP server connection.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpConnectionStatus {
    /// Connected and ready to serve tool calls.
    Connected,
    /// Disconnected; tool calls will fail immediately.
    Disconnected,
}

struct McpConnectionState {
    status: McpConnectionStatus,
    peer: Option<Peer<RoleClient>>,
    monitor: Option<JoinHandle<()>>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum SseBearerResolutionError {
    #[error("credential resolution timed out for {key}")]
    Timeout { key: String },
    #[error(transparent)]
    Credential(#[from] CredentialError),
    #[error("credential type mismatch for {key}: expected {expected:?}, got {actual:?}")]
    TypeMismatch {
        key: String,
        expected: CredentialType,
        actual: CredentialType,
    },
    #[error("unsupported credential type resolved for {key}")]
    UnsupportedCredential { key: String },
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ResolverBackedSseHttpClientError {
    #[error(transparent)]
    Credential(#[from] SseBearerResolutionError),
    #[error(transparent)]
    Http(#[from] reqwest::Error),
}

#[derive(Clone)]
struct ResolverBackedSseHttpClient {
    inner: reqwest::Client,
    bearer_auth: SseBearerAuth,
    credential_resolver: Arc<dyn CredentialResolver>,
}

impl ResolverBackedSseHttpClient {
    fn new(bearer_auth: SseBearerAuth, credential_resolver: Arc<dyn CredentialResolver>) -> Self {
        crate::ensure_default_crypto_provider();
        Self {
            inner: reqwest::Client::default(),
            bearer_auth,
            credential_resolver,
        }
    }

    async fn resolve_bearer_token(&self) -> Result<String, ResolverBackedSseHttpClientError> {
        resolve_sse_bearer_secret(&self.bearer_auth, self.credential_resolver.as_ref())
            .await
            .map_err(ResolverBackedSseHttpClientError::from)
    }
}

impl StreamableHttpClient for ResolverBackedSseHttpClient {
    type Error = ResolverBackedSseHttpClientError;

    async fn post_message(
        &self,
        uri: Arc<str>,
        message: rmcp::model::ClientJsonRpcMessage,
        session_id: Option<Arc<str>>,
        _auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<StreamableHttpPostResponse, StreamableHttpError<Self::Error>> {
        let bearer_token = self
            .resolve_bearer_token()
            .await
            .map_err(StreamableHttpError::Client)?;
        <reqwest::Client as StreamableHttpClient>::post_message(
            &self.inner,
            uri,
            message,
            session_id,
            Some(bearer_token),
            custom_headers,
        )
        .await
        .map_err(map_reqwest_streamable_http_error)
    }

    async fn delete_session(
        &self,
        uri: Arc<str>,
        session_id: Arc<str>,
        _auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<(), StreamableHttpError<Self::Error>> {
        let bearer_token = self
            .resolve_bearer_token()
            .await
            .map_err(StreamableHttpError::Client)?;
        <reqwest::Client as StreamableHttpClient>::delete_session(
            &self.inner,
            uri,
            session_id,
            Some(bearer_token),
            custom_headers,
        )
        .await
        .map_err(map_reqwest_streamable_http_error)
    }

    /// `session_id` is `None` when rmcp resumes a stateless response from
    /// `last_event_id` alone; it is forwarded as-is.
    async fn get_stream(
        &self,
        uri: Arc<str>,
        session_id: Option<Arc<str>>,
        last_event_id: Option<String>,
        _auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
    ) -> Result<BoxStream<'static, Result<Sse, SseError>>, StreamableHttpError<Self::Error>> {
        let bearer_token = self
            .resolve_bearer_token()
            .await
            .map_err(StreamableHttpError::Client)?;
        <reqwest::Client as StreamableHttpClient>::get_stream(
            &self.inner,
            uri,
            session_id,
            last_event_id,
            Some(bearer_token),
            custom_headers,
        )
        .await
        .map_err(map_reqwest_streamable_http_error)
    }

    /// Overridden rather than left to the default, which would delegate to
    /// [`Self::get_stream`] and drop `max_sse_event_size` — the transport-wide
    /// limit is applied inside the client, so forwarding to `reqwest`'s own
    /// override is the only way it reaches the byte layer.
    async fn get_stream_with_max_sse_event_size(
        &self,
        uri: Arc<str>,
        session_id: Option<Arc<str>>,
        last_event_id: Option<String>,
        _auth_header: Option<String>,
        custom_headers: HashMap<HeaderName, HeaderValue>,
        max_sse_event_size: usize,
    ) -> Result<BoxStream<'static, Result<Sse, SseError>>, StreamableHttpError<Self::Error>> {
        let bearer_token = self
            .resolve_bearer_token()
            .await
            .map_err(StreamableHttpError::Client)?;
        <reqwest::Client as StreamableHttpClient>::get_stream_with_max_sse_event_size(
            &self.inner,
            uri,
            session_id,
            last_event_id,
            Some(bearer_token),
            custom_headers,
            max_sse_event_size,
        )
        .await
        .map_err(map_reqwest_streamable_http_error)
    }
}

/// A connection to a single MCP server.
///
/// Holds a cloned `Peer<RoleClient>` for making tool calls and a background
/// monitor task that awaits the service lifecycle. When the remote transport
/// closes, the monitor transitions the shared state to `Disconnected` and
/// sends an `AgentEvent::McpServerDisconnected` on the optional event channel.
///
/// Created via [`McpConnection::connect`] or [`McpConnection::from_service`].
pub struct McpConnection {
    /// The server configuration used to establish this connection.
    pub config: McpServerConfig,
    /// Discovered tools from the server, as owned metadata captured at
    /// discovery time (before namespacing/filtering).
    pub discovered_tools: Vec<McpToolInfo>,
    /// Shared connection state used by callers, shutdown, and the monitor task.
    state: Arc<Mutex<McpConnectionState>>,
    /// Optional event channel for emitting MCP lifecycle events such as
    /// `McpToolCallStarted` / `McpToolCallCompleted`. Connect, discovery, and
    /// disconnect events are emitted through this sender during
    /// [`connect`](Self::connect) / [`from_service`](Self::from_service) and
    /// the background monitor task respectively.
    event_tx: Option<UnboundedSender<AgentEvent>>,
}

impl std::fmt::Debug for McpConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpConnection")
            .field("config", &self.config)
            .field("discovered_tools", &self.discovered_tools.len())
            .field("status", &self.status())
            .finish_non_exhaustive()
    }
}

impl McpConnection {
    /// Returns the current connection status.
    pub fn status(&self) -> McpConnectionStatus {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .status
    }

    /// Create a disconnected connection placeholder.
    ///
    /// Useful for tests that only inspect tool metadata without establishing
    /// a real connection. Calls to `call_tool()` will fail immediately.
    pub fn disconnected(config: McpServerConfig) -> Self {
        Self {
            config,
            discovered_tools: Vec::new(),
            state: Arc::new(Mutex::new(McpConnectionState {
                status: McpConnectionStatus::Disconnected,
                peer: None,
                monitor: None,
            })),
            event_tx: None,
        }
    }

    /// Shared reference to the optional event sender.
    ///
    /// Used by tool wrappers to emit `McpToolCallStarted` /
    /// `McpToolCallCompleted` around forwarded calls.
    pub(crate) const fn event_tx(&self) -> Option<&UnboundedSender<AgentEvent>> {
        self.event_tx.as_ref()
    }

    /// Create a connection from a pre-established service.
    ///
    /// Performs tool discovery on the already-connected service and spawns the
    /// background lifecycle monitor. Useful for testing with in-process mock
    /// servers or when the transport is managed externally — wrap the `rmcp`
    /// service in an [`McpServiceHandle`] via [`McpServiceHandle::from_rmcp`].
    pub async fn from_service(
        config: McpServerConfig,
        service: McpServiceHandle,
        event_tx: Option<UnboundedSender<AgentEvent>>,
    ) -> Result<Self, McpError> {
        let McpServiceHandle { peer, waiting } = service;
        let waiting = waiting.into_inner().unwrap_or_else(PoisonError::into_inner);

        let discovered_tools = discover_tools(&config, &peer).await?;

        info!(
            server = %config.name,
            tool_count = discovered_tools.len(),
            "MCP server connected via provided service, tools discovered"
        );

        let state = Arc::new(Mutex::new(McpConnectionState {
            status: McpConnectionStatus::Connected,
            peer: Some(peer),
            monitor: None,
        }));
        let monitor = spawn_monitor(
            waiting,
            Arc::clone(&state),
            config.name.clone(),
            event_tx.clone(),
        );
        state.lock().unwrap_or_else(PoisonError::into_inner).monitor = Some(monitor);

        emit_event(event_tx.as_ref(), || {
            crate::event::server_connected(&config.name)
        });
        emit_event(event_tx.as_ref(), || {
            crate::event::tools_discovered(&config.name, discovered_tools.len())
        });

        Ok(Self {
            config,
            discovered_tools,
            state,
            event_tx,
        })
    }

    /// Connect to an MCP server using the configured transport.
    ///
    /// Supports stdio and SSE (HTTP) transports. Spawns a background lifecycle
    /// monitor that sends `AgentEvent::McpServerDisconnected` on `event_tx`
    /// when the underlying service terminates.
    ///
    /// For SSE, transient stream drops and stale-session recovery are handled
    /// by rmcp's streamable HTTP transport. This wrapper only transitions to
    /// [`McpConnectionStatus::Disconnected`] once rmcp has given up and the
    /// service itself exits.
    pub async fn connect(
        config: McpServerConfig,
        event_tx: Option<UnboundedSender<AgentEvent>>,
    ) -> Result<Self, McpError> {
        Self::connect_with_resolver(config, None, event_tx).await
    }

    /// Connect to an MCP server using the configured transport and optional
    /// credential resolver for SSE bearer auth.
    pub async fn connect_with_resolver(
        config: McpServerConfig,
        credential_resolver: Option<Arc<dyn CredentialResolver>>,
        event_tx: Option<UnboundedSender<AgentEvent>>,
    ) -> Result<Self, McpError> {
        let service = match config.connect_timeout() {
            Some(timeout) => tokio::time::timeout(
                timeout,
                Self::connect_transport(&config, credential_resolver.clone()),
            )
            .await
            .map_err(|_| McpError::ConnectionFailed {
                server: config.name.clone(),
                reason: format!(
                    "connection handshake timed out after {} ms",
                    timeout.as_millis()
                ),
                source: None,
            })??,
            None => Self::connect_transport(&config, credential_resolver.clone()).await?,
        };

        let peer = service.peer().clone();
        let waiting: ServiceWaiting = Box::pin(service.waiting());

        let discovered_tools = discover_tools(&config, &peer).await?;

        info!(
            server = %config.name,
            tool_count = discovered_tools.len(),
            "MCP server connected, tools discovered"
        );

        let state = Arc::new(Mutex::new(McpConnectionState {
            status: McpConnectionStatus::Connected,
            peer: Some(peer),
            monitor: None,
        }));
        let monitor = spawn_monitor(
            waiting,
            Arc::clone(&state),
            config.name.clone(),
            event_tx.clone(),
        );
        state.lock().unwrap_or_else(PoisonError::into_inner).monitor = Some(monitor);

        emit_event(event_tx.as_ref(), || {
            crate::event::server_connected(&config.name)
        });
        emit_event(event_tx.as_ref(), || {
            crate::event::tools_discovered(&config.name, discovered_tools.len())
        });

        Ok(Self {
            config,
            discovered_tools,
            state,
            event_tx,
        })
    }

    /// Connect to a stdio-based MCP server subprocess.
    async fn connect_stdio(
        command: &str,
        args: &[String],
        env: &std::collections::HashMap<String, String>,
        server_name: &str,
        handler: Option<Arc<dyn McpElicitationHandler>>,
    ) -> Result<RunningService<RoleClient, SwinkClient>, McpError> {
        let cmd = build_stdio_command(command, args, env);

        let transport = TokioChildProcess::new(cmd).map_err(|e| McpError::SpawnFailed {
            server: server_name.to_string(),
            source: e,
        })?;

        let service = SwinkClient::new(client_info(), server_name, handler)
            .serve_client(transport)
            .await
            .map_err(|source| McpError::ProtocolError {
                server: server_name.to_string(),
                context: "connection handshake",
                source: Box::new(source),
            })?;

        Ok(service)
    }

    /// Connect to a remote MCP server via HTTP streaming transport.
    async fn connect_sse(
        url: &str,
        bearer_token: Option<&str>,
        headers: &HashMap<String, String>,
        server_name: &str,
        handler: Option<Arc<dyn McpElicitationHandler>>,
    ) -> Result<RunningService<RoleClient, SwinkClient>, McpError> {
        crate::ensure_default_crypto_provider();
        let mut config = StreamableHttpClientTransportConfig::with_uri(url);
        if let Some(token) = bearer_token {
            config = config.auth_header(token.to_owned());
        }
        if !headers.is_empty() {
            config = config.custom_headers(parse_custom_headers(headers, server_name)?);
        }

        let transport = StreamableHttpClientTransport::from_config(config);

        SwinkClient::new(client_info(), server_name, handler)
            .serve_client(transport)
            .await
            .map_err(|source| McpError::ProtocolError {
                server: server_name.to_string(),
                context: "HTTP streaming handshake",
                source: Box::new(source),
            })
    }

    async fn connect_transport(
        config: &McpServerConfig,
        credential_resolver: Option<Arc<dyn CredentialResolver>>,
    ) -> Result<RunningService<RoleClient, SwinkClient>, McpError> {
        let handler = config.elicitation_handler();
        match &config.transport {
            McpTransport::Stdio { command, args, env } => {
                Self::connect_stdio(command, args, env, &config.name, handler).await
            }
            McpTransport::StreamableHttp {
                url,
                bearer_token,
                bearer_auth,
                headers,
            } => {
                if bearer_auth.is_some() && bearer_token.is_some() {
                    warn!(
                        server = %config.name,
                        "both bearer_token and bearer_auth are configured; bearer_auth takes precedence"
                    );
                }
                match bearer_auth.as_ref() {
                    Some(bearer_auth) => {
                        let credential_resolver =
                            credential_resolver.ok_or_else(|| McpError::ConnectionFailed {
                                server: config.name.clone(),
                                reason: format!(
                                    "SSE bearer auth for credential `{}` requires a credential \
                                     resolver",
                                    bearer_auth.credential_key
                                ),
                                source: None,
                            })?;
                        Self::connect_sse_with_resolver(
                            url,
                            bearer_auth,
                            credential_resolver,
                            headers,
                            &config.name,
                            handler,
                        )
                        .await
                    }
                    None => {
                        Self::connect_sse(
                            url,
                            bearer_token.as_deref(),
                            headers,
                            &config.name,
                            handler,
                        )
                        .await
                    }
                }
            }
        }
    }

    /// Connect to a remote MCP server via HTTP streaming transport, resolving
    /// bearer auth on every HTTP request so rmcp reconnect/reinit paths can
    /// pick up rotated credentials.
    async fn connect_sse_with_resolver(
        url: &str,
        bearer_auth: &SseBearerAuth,
        credential_resolver: Arc<dyn CredentialResolver>,
        headers: &HashMap<String, String>,
        server_name: &str,
        handler: Option<Arc<dyn McpElicitationHandler>>,
    ) -> Result<RunningService<RoleClient, SwinkClient>, McpError> {
        resolve_sse_bearer_secret(bearer_auth, credential_resolver.as_ref())
            .await
            .map_err(|error| sse_bearer_resolution_error(error, server_name))?;

        let mut config = StreamableHttpClientTransportConfig::with_uri(url);
        if !headers.is_empty() {
            config = config.custom_headers(parse_custom_headers(headers, server_name)?);
        }

        let transport = StreamableHttpClientTransport::with_client(
            ResolverBackedSseHttpClient::new(bearer_auth.clone(), credential_resolver),
            config,
        );

        SwinkClient::new(client_info(), server_name, handler)
            .serve_client(transport)
            .await
            .map_err(|source| McpError::ProtocolError {
                server: server_name.to_string(),
                context: "HTTP streaming handshake",
                source: Box::new(source),
            })
    }

    /// Call a tool on the connected MCP server.
    ///
    /// The raw MCP result is converted into an owned [`AgentToolResult`];
    /// unsupported content types degrade to descriptive text blocks and
    /// `structuredContent` is kept as `details.structured_content` (see
    /// [`AgentToolResult::details`]).
    ///
    /// An `input_required` result is answered through the server's
    /// elicitation handler and the call is resent. Without a handler, or
    /// when it asks for input other than form elicitation, the call fails
    /// with [`McpError::InputRequired`].
    ///
    /// Returns an error if the connection is disconnected.
    pub async fn call_tool(
        &self,
        tool_name: &str,
        arguments: Value,
    ) -> Result<AgentToolResult, McpError> {
        self.call_tool_with_input(tool_name, arguments, None, BTreeMap::new())
            .await
    }

    /// Resend a tool call that ended in [`McpError::InputRequired`], with the
    /// returned `request_state` and an answer for each elicitation key.
    ///
    /// `tool_name` and `arguments` must match the original call.
    pub async fn call_tool_with_input(
        &self,
        tool_name: &str,
        arguments: Value,
        request_state: Option<String>,
        responses: BTreeMap<String, McpElicitationResponse>,
    ) -> Result<AgentToolResult, McpError> {
        let peer = {
            let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if state.status == McpConnectionStatus::Disconnected {
                return Err(self.tool_call_failed(tool_name, "server is disconnected", None));
            }

            state
                .peer
                .clone()
                .ok_or_else(|| self.tool_call_failed(tool_name, "no active session", None))?
        };

        let json_args = match arguments {
            Value::Object(map) => Some(map),
            Value::Null => None,
            _ => {
                warn!(
                    server = %self.config.name,
                    tool = %tool_name,
                    "tool arguments are not a JSON object, wrapping"
                );
                let mut map = serde_json::Map::new();
                map.insert("value".to_string(), arguments);
                Some(map)
            }
        };

        let mut params = CallToolRequestParams::new(tool_name.to_string());
        params.arguments = json_args;
        params.request_state = request_state;
        params.input_responses = input_responses(responses);

        let handler = self.config.elicitation_handler();
        for _ in 0..MAX_INPUT_ROUNDS {
            let response = peer
                .call_tool_once(params.clone())
                .await
                .map_err(|source| {
                    self.tool_call_failed(tool_name, &source.to_string(), Some(Box::new(source)))
                })?;
            let result = match response {
                CallToolResponse::Complete(result) => result,
                CallToolResponse::InputRequired(result) => {
                    let (input, answerable) = input_required(&self.config.name, tool_name, result);
                    let Some(handler) = handler.as_ref().filter(|_| answerable) else {
                        return Err(McpError::InputRequired {
                            server: self.config.name.clone(),
                            tool: tool_name.to_string(),
                            input,
                        });
                    };
                    let mut answers = BTreeMap::new();
                    for (key, elicitation) in input.elicitations {
                        answers.insert(key, handler.elicit(elicitation).await);
                    }
                    params.request_state = input.request_state;
                    params.input_responses = input_responses(answers);
                    continue;
                }
                _ => {
                    return Err(self.tool_call_failed(
                        tool_name,
                        "server returned an unsupported tool call result",
                        None,
                    ));
                }
            };
            return Ok(convert::call_result_to_agent_result(&result));
        }
        Err(self.tool_call_failed(
            tool_name,
            &format!("input_required did not complete within {MAX_INPUT_ROUNDS} rounds"),
            None,
        ))
    }

    fn tool_call_failed(
        &self,
        tool_name: &str,
        reason: &str,
        source: Option<Box<dyn std::error::Error + Send + Sync>>,
    ) -> McpError {
        McpError::ToolCallFailed {
            server: self.config.name.clone(),
            tool: tool_name.to_string(),
            reason: reason.to_string(),
            source,
        }
    }

    /// Shut down the connection gracefully.
    ///
    /// Aborts the monitor task (which drops the underlying `RunningService`).
    /// For stdio servers, rmcp's `ChildWithCleanup` terminates the subprocess
    /// on drop. For SSE servers, the HTTP connection is closed. Explicit
    /// shutdown also emits `McpServerDisconnected` because the monitor only
    /// reports transport-driven exits.
    pub async fn shutdown(&self) {
        let (monitor, should_emit_disconnect) = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            let was_live = state.status == McpConnectionStatus::Connected
                || state.peer.is_some()
                || state.monitor.is_some();
            state.status = McpConnectionStatus::Disconnected;
            state.peer = None;
            (state.monitor.take(), was_live)
        };

        if let Some(monitor) = monitor {
            monitor.abort();
            let _ = monitor.await;
        }

        if should_emit_disconnect {
            emit_event(self.event_tx.as_ref(), || {
                crate::event::server_disconnected(&self.config.name, "shutdown")
            });
        }
    }
}

fn build_stdio_command(
    command: &str,
    args: &[String],
    env: &HashMap<String, String>,
) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(command);
    cmd.args(args);
    cmd.env_clear();
    for (key, value) in env {
        cmd.env(key, value);
    }
    cmd
}

async fn discover_tools(
    config: &McpServerConfig,
    peer: &Peer<RoleClient>,
) -> Result<Vec<McpToolInfo>, McpError> {
    let discovered_tools = match config.discovery_timeout() {
        Some(timeout) => tokio::time::timeout(timeout, peer.list_all_tools())
            .await
            .map_err(|_| McpError::ConnectionFailed {
                server: config.name.clone(),
                reason: format!("tool discovery timed out after {} ms", timeout.as_millis()),
                source: None,
            })?
            .map_err(|source| McpError::ProtocolError {
                server: config.name.clone(),
                context: "tool discovery",
                source: Box::new(source),
            })?,
        None => peer
            .list_all_tools()
            .await
            .map_err(|source| McpError::ProtocolError {
                server: config.name.clone(),
                context: "tool discovery",
                source: Box::new(source),
            })?,
    };

    Ok(discovered_tools
        .iter()
        .map(McpToolInfo::from_rmcp)
        .collect())
}

async fn resolve_sse_bearer_secret(
    bearer_auth: &SseBearerAuth,
    credential_resolver: &dyn CredentialResolver,
) -> Result<String, SseBearerResolutionError> {
    let resolve_future = credential_resolver.resolve(&bearer_auth.credential_key);
    let credential = tokio::time::timeout(Duration::from_secs(30), resolve_future)
        .await
        .map_err(|_| SseBearerResolutionError::Timeout {
            key: bearer_auth.credential_key.clone(),
        })??;

    let actual_type = resolved_credential_type(&credential, &bearer_auth.credential_key)?;
    if actual_type != bearer_auth.credential_type {
        return Err(SseBearerResolutionError::TypeMismatch {
            key: bearer_auth.credential_key.clone(),
            expected: bearer_auth.credential_type,
            actual: actual_type,
        });
    }

    Ok(resolved_credential_secret(&credential, &bearer_auth.credential_key)?.to_string())
}

fn sse_bearer_resolution_error(error: SseBearerResolutionError, server_name: &str) -> McpError {
    let reason = match &error {
        SseBearerResolutionError::Timeout { key } => {
            format!("timed out resolving SSE credential `{key}`")
        }
        SseBearerResolutionError::Credential(error) => {
            format!("failed to resolve SSE credential: {error}")
        }
        SseBearerResolutionError::TypeMismatch {
            key,
            expected,
            actual,
        } => {
            format!(
                "SSE credential type mismatch for `{key}`: expected {expected:?}, got {actual:?}"
            )
        }
        SseBearerResolutionError::UnsupportedCredential { key } => {
            format!("unsupported credential type resolved for `{key}`")
        }
    };

    McpError::ConnectionFailed {
        server: server_name.to_string(),
        reason,
        source: Some(Box::new(error)),
    }
}

fn map_reqwest_streamable_http_error(
    error: StreamableHttpError<reqwest::Error>,
) -> StreamableHttpError<ResolverBackedSseHttpClientError> {
    match error {
        StreamableHttpError::Sse(error) => StreamableHttpError::Sse(error),
        StreamableHttpError::Io(error) => StreamableHttpError::Io(error),
        StreamableHttpError::Client(error) => {
            StreamableHttpError::Client(ResolverBackedSseHttpClientError::Http(error))
        }
        StreamableHttpError::UnexpectedEndOfStream => StreamableHttpError::UnexpectedEndOfStream,
        StreamableHttpError::UnexpectedServerResponse(error) => {
            StreamableHttpError::UnexpectedServerResponse(error)
        }
        StreamableHttpError::UnexpectedContentType(content_type) => {
            StreamableHttpError::UnexpectedContentType(content_type)
        }
        StreamableHttpError::ServerDoesNotSupportSse => {
            StreamableHttpError::ServerDoesNotSupportSse
        }
        StreamableHttpError::ServerDoesNotSupportDeleteSession => {
            StreamableHttpError::ServerDoesNotSupportDeleteSession
        }
        StreamableHttpError::TokioJoinError(error) => StreamableHttpError::TokioJoinError(error),
        StreamableHttpError::Deserialize(error) => StreamableHttpError::Deserialize(error),
        StreamableHttpError::TransportChannelClosed => StreamableHttpError::TransportChannelClosed,
        StreamableHttpError::AuthRequired(error) => StreamableHttpError::AuthRequired(error),
        StreamableHttpError::InsufficientScope(error) => {
            StreamableHttpError::InsufficientScope(error)
        }
        StreamableHttpError::ReservedHeaderConflict(header) => {
            StreamableHttpError::ReservedHeaderConflict(header)
        }
        StreamableHttpError::SessionExpired => StreamableHttpError::SessionExpired,
        StreamableHttpError::HttpStatus(error) => StreamableHttpError::HttpStatus(error),
        other => StreamableHttpError::UnexpectedServerResponse(
            format!("unexpected streamable HTTP error: {other:?}").into(),
        ),
    }
}

fn resolved_credential_type(
    credential: &ResolvedCredential,
    key: &str,
) -> Result<CredentialType, SseBearerResolutionError> {
    match credential {
        ResolvedCredential::ApiKey(_) => Ok(CredentialType::ApiKey),
        ResolvedCredential::Bearer(_) => Ok(CredentialType::Bearer),
        ResolvedCredential::OAuth2AccessToken(_) => Ok(CredentialType::OAuth2),
        &_ => Err(SseBearerResolutionError::UnsupportedCredential {
            key: key.to_string(),
        }),
    }
}

fn resolved_credential_secret<'a>(
    credential: &'a ResolvedCredential,
    key: &str,
) -> Result<&'a str, SseBearerResolutionError> {
    match credential {
        ResolvedCredential::ApiKey(secret)
        | ResolvedCredential::Bearer(secret)
        | ResolvedCredential::OAuth2AccessToken(secret) => Ok(secret),
        &_ => Err(SseBearerResolutionError::UnsupportedCredential {
            key: key.to_string(),
        }),
    }
}

fn parse_custom_headers(
    headers: &HashMap<String, String>,
    server_name: &str,
) -> Result<HashMap<HeaderName, HeaderValue>, McpError> {
    headers
        .iter()
        .map(|(name, value)| {
            let header_name = HeaderName::from_bytes(name.as_bytes()).map_err(|error| {
                McpError::ConnectionFailed {
                    server: server_name.to_string(),
                    reason: format!("invalid SSE header name `{name}`: {error}"),
                    source: Some(Box::new(error)),
                }
            })?;
            let header_value =
                HeaderValue::from_str(value).map_err(|error| McpError::ConnectionFailed {
                    server: server_name.to_string(),
                    reason: format!("invalid SSE header value for `{name}`: {error}"),
                    source: Some(Box::new(error)),
                })?;
            Ok((header_name, header_value))
        })
        .collect()
}

impl Drop for McpConnection {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.status = McpConnectionStatus::Disconnected;
        state.peer = None;
        if let Some(monitor) = state.monitor.take() {
            monitor.abort();
        }
    }
}

/// Send an event on the optional channel, ignoring closed-receiver errors.
///
/// The emitter is lazy so we never allocate event payloads when no channel
/// is wired.
pub fn emit_event(
    event_tx: Option<&UnboundedSender<AgentEvent>>,
    build: impl FnOnce() -> AgentEvent,
) {
    if let Some(tx) = event_tx {
        let _ = tx.send(build());
    }
}

fn input_responses(
    responses: BTreeMap<String, McpElicitationResponse>,
) -> Option<rmcp::model::InputResponses> {
    (!responses.is_empty()).then(|| {
        responses
            .into_iter()
            .map(|(key, response)| {
                let value = serde_json::to_value(elicit_result(response)).unwrap_or(Value::Null);
                (key, value)
            })
            .collect()
    })
}

/// Build the `ClientConfig` used for MCP handshakes.
fn client_info() -> ClientConfig {
    let mut info = ClientConfig::default();
    info.client_info = Implementation::new("swink-agent-mcp", env!("CARGO_PKG_VERSION"));
    info
}

/// Spawn a background task that awaits the service lifecycle.
///
/// When the underlying service exits with `QuitReason::Closed` or a join error,
/// the shared state is updated to `Disconnected` and
/// `McpServerDisconnected` is sent on `event_tx`. Voluntary cancellations
/// (`QuitReason::Cancelled`) and join errors are silently ignored since they
/// are initiated by the caller via `shutdown()`.
fn spawn_monitor(
    waiting: ServiceWaiting,
    state: Arc<Mutex<McpConnectionState>>,
    server_name: String,
    event_tx: Option<UnboundedSender<AgentEvent>>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        if let Ok(QuitReason::Closed | QuitReason::JoinError(_)) = waiting.await {
            let mut state = state.lock().unwrap_or_else(PoisonError::into_inner);
            state.status = McpConnectionStatus::Disconnected;
            state.peer = None;
            state.monitor = None;
            drop(state);

            if let Some(ref tx) = event_tx {
                let _ = tx.send(crate::event::server_disconnected(
                    &server_name,
                    "transport closed",
                ));
            }
        }
        // Cancelled by shutdown() or other future variants; no event needed.
    })
}

#[cfg(test)]
#[path = "connection_tests.rs"]
mod tests;
