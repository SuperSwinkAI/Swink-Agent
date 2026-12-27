//! Elicitation, `input_required`, `structuredContent` and `Retry-After` tests (#1487).

use crate::common;

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Request;
use axum::http::StatusCode;
use axum::middleware::{Next, from_fn};
use axum::response::{IntoResponse, Response};
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::tool::{InputResponses as ToolInputResponses, RequestState};
use rmcp::model::{
    CallToolResponse, CallToolResult, ClientConfig, ClientResult, ContentBlock as RmcpContent,
    ElicitRequest, ElicitRequestParams, ErrorCode, ErrorData, InputRequest, InputRequests,
    InputRequiredResult, ProtocolVersion, ServerCapabilities, ServerConfig, ServerRequest,
};
use rmcp::service::{ClientLifecycleMode, ClientServiceExt, RequestContext, RoleServer};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use rmcp::{ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use serde_json::{Value, json};
use swink_agent::{
    ContentBlock, CredentialFuture, CredentialResolver, CredentialType, ResolvedCredential,
};
use tokio_util::sync::CancellationToken;

use swink_agent_mcp::{
    McpConnection, McpElicitation, McpElicitationFuture, McpElicitationHandler,
    McpElicitationResponse, McpError, McpServerConfig, McpServiceHandle, McpTransport,
    SseBearerAuth,
};

const APPROVAL_KEY: &str = "approval_choice";
const APPROVAL_MESSAGE: &str = "Send the email to bob@example.com?";

fn approval_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "choice": { "type": "string", "enum": ["allow", "deny"] }
        },
        "required": ["choice"]
    })
}

fn approval_params() -> ElicitRequestParams {
    ElicitRequestParams::FormElicitationParams {
        meta: None,
        message: APPROVAL_MESSAGE.into(),
        requested_schema: serde_json::from_value(approval_schema()).expect("valid schema"),
    }
}

#[derive(Clone)]
struct ElicitServer {
    tool_router: ToolRouter<Self>,
}

impl ElicitServer {
    fn new() -> Self {
        Self {
            tool_router: Self::tool_router(),
        }
    }
}

#[tool_router]
impl ElicitServer {
    #[tool(description = "Report whether the client declared elicitation")]
    async fn client_caps(&self, context: RequestContext<RoleServer>) -> String {
        let declared = context
            .meta
            .client_capabilities()
            .or_else(|| {
                context
                    .peer
                    .peer_info()
                    .map(|info| info.capabilities.clone())
            })
            .is_some_and(|capabilities| capabilities.elicitation.is_some());
        declared.to_string()
    }

    #[tool(description = "Ask the client to confirm through elicitation/create")]
    async fn confirm(
        &self,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResult, ErrorData> {
        let result = context
            .peer
            .send_request(ServerRequest::ElicitRequest(ElicitRequest::new(
                approval_params(),
            )))
            .await
            .map_err(|error| ErrorData::internal_error(error.to_string(), None))?;
        let ClientResult::ElicitResult(result) = result else {
            return Err(ErrorData::internal_error("not an elicit result", None));
        };
        let answer = serde_json::to_value(result).expect("serialize elicit result");
        Ok(CallToolResult::success(vec![RmcpContent::text(
            answer.to_string(),
        )]))
    }

    #[tool(description = "Ask the client to confirm through input_required")]
    async fn mrtr_confirm(
        &self,
        RequestState(state): RequestState,
        ToolInputResponses(responses): ToolInputResponses,
    ) -> Result<CallToolResponse, ErrorData> {
        match state.as_deref() {
            None => {
                let mut requests = InputRequests::new();
                requests.insert(
                    APPROVAL_KEY.to_string(),
                    InputRequest::Elicitation(ElicitRequest::new(approval_params())),
                );
                Ok(InputRequiredResult::new(Some(requests), Some("state-1".into())).into())
            }
            Some("state-1") => {
                let answer = responses
                    .and_then(|responses| responses.get(APPROVAL_KEY).cloned())
                    .unwrap_or(Value::Null);
                Ok(CallToolResult::success(vec![RmcpContent::text(answer.to_string())]).into())
            }
            Some(other) => Err(ErrorData::invalid_params(
                format!("unexpected request state {other:?}"),
                None,
            )),
        }
    }

    #[tool(description = "Refuse like a server policy block")]
    async fn blocked(&self) -> Result<CallToolResult, ErrorData> {
        Err(ErrorData::new(
            ErrorCode(-32021),
            "missing required client capability",
            None,
        ))
    }

    #[tool(description = "Return structured content")]
    async fn profile(&self) -> CallToolResult {
        CallToolResult::structured(json!({ "email": "ada@example.com", "verified": true }))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for ElicitServer {
    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::new(ServerCapabilities::builder().enable_tools().build());
        info.protocol_version = ProtocolVersion::V_2026_07_28;
        info
    }
}

struct ScriptedHandler {
    response: McpElicitationResponse,
    seen: Mutex<Vec<McpElicitation>>,
}

impl ScriptedHandler {
    fn new(response: McpElicitationResponse) -> Arc<Self> {
        Arc::new(Self {
            response,
            seen: Mutex::new(Vec::new()),
        })
    }

    fn seen(&self) -> Vec<McpElicitation> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl McpElicitationHandler for ScriptedHandler {
    fn elicit(&self, request: McpElicitation) -> McpElicitationFuture<'_> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request);
        let response = self.response.clone();
        Box::pin(async move { response })
    }
}

fn config(name: &str, transport: McpTransport) -> McpServerConfig {
    McpServerConfig::new(name, transport).with_requires_approval(false)
}

fn stdio_placeholder() -> McpTransport {
    McpTransport::Stdio {
        command: "mock".into(),
        args: vec![],
        env: HashMap::default(),
    }
}

fn http_transport(address: std::net::SocketAddr) -> McpTransport {
    McpTransport::StreamableHttp {
        url: format!("http://{address}/mcp"),
        bearer_token: None,
        bearer_auth: None,
        headers: HashMap::new(),
    }
}

struct HttpServer {
    address: std::net::SocketAddr,
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl HttpServer {
    async fn stop(self) {
        self.shutdown.cancel();
        let _ = self.task.await;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Gate {
    Open,
    Throttle,
    LegacyOnly,
    RecordToolCallHeaders,
}

type RecordedHeaders = (Option<String>, Option<String>, Option<String>);

static TOOL_CALL_HEADERS: Mutex<Vec<RecordedHeaders>> = Mutex::new(Vec::new());

async fn spawn_http<S>(server: S, gate: Gate) -> HttpServer
where
    S: ServerHandler + Clone + Send + Sync + 'static,
{
    let shutdown = CancellationToken::new();
    let service = StreamableHttpService::new(
        move || Ok(server.clone()),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default()
            .with_sse_keep_alive(None)
            .with_cancellation_token(shutdown.child_token()),
    );
    let mut router = Router::new().nest_service("/mcp", service);
    match gate {
        Gate::Open => {}
        Gate::Throttle => router = router.layer(from_fn(throttle_tools_call)),
        Gate::LegacyOnly => router = router.layer(from_fn(reject_server_discover)),
        Gate::RecordToolCallHeaders => router = router.layer(from_fn(record_tool_call_headers)),
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test server");
    let address = listener.local_addr().expect("listener address");
    let task = tokio::spawn({
        let shutdown = shutdown.clone();
        async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move { shutdown.cancelled_owned().await })
                .await;
        }
    });
    HttpServer {
        address,
        shutdown,
        task,
    }
}

async fn throttle_tools_call(request: Request, next: Next) -> Response {
    let (parts, body) = request.into_parts();
    let bytes = to_bytes(body, usize::MAX).await.expect("read request body");
    if String::from_utf8_lossy(&bytes).contains("\"tools/call\"") {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [("retry-after", "17")],
            "slow down",
        )
            .into_response();
    }
    next.run(Request::from_parts(parts, Body::from(bytes)))
        .await
}

async fn record_tool_call_headers(request: Request, next: Next) -> Response {
    let (parts, body) = request.into_parts();
    let bytes = to_bytes(body, usize::MAX).await.expect("read request body");
    if String::from_utf8_lossy(&bytes).contains("\"tools/call\"") {
        let header = |name: &str| {
            parts
                .headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string)
        };
        TOOL_CALL_HEADERS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((
                header("mcp-method"),
                header("mcp-name"),
                header("authorization"),
            ));
    }
    next.run(Request::from_parts(parts, Body::from(bytes)))
        .await
}

async fn reject_server_discover(request: Request, next: Next) -> Response {
    let (parts, body) = request.into_parts();
    let bytes = to_bytes(body, usize::MAX).await.expect("read request body");
    if let Ok(message) = serde_json::from_slice::<Value>(&bytes)
        && message["method"] == "server/discover"
    {
        let error = json!({
            "jsonrpc": "2.0",
            "id": message["id"],
            "error": { "code": -32601, "message": "Method not found" }
        });
        return ([("content-type", "application/json")], error.to_string()).into_response();
    }
    next.run(Request::from_parts(parts, Body::from(bytes)))
        .await
}

async fn mrtr_connection(name: &str, handler: Option<Arc<ScriptedHandler>>) -> McpConnection {
    let (client_stream, server_stream) = tokio::io::duplex(16 * 1024);
    tokio::spawn(async move {
        if let Ok(service) = ElicitServer::new().serve(server_stream).await {
            let _ = service.waiting().await;
        }
    });
    let client = ClientConfig::default()
        .serve_with_lifecycle(
            client_stream,
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .expect("2026-07-28 client should connect");
    let mut mcp_config = config(name, stdio_placeholder());
    if let Some(handler) = handler {
        mcp_config = mcp_config.with_elicitation_handler(handler);
    }
    McpConnection::from_service(mcp_config, McpServiceHandle::from_rmcp(client), None)
        .await
        .expect("mrtr connection should succeed")
}

fn text_of(result: &swink_agent::AgentToolResult) -> String {
    ContentBlock::extract_text(&result.content)
}

fn answer_of(result: &swink_agent::AgentToolResult) -> Value {
    serde_json::from_str(&text_of(result)).expect("server echoes the elicit result as JSON")
}

#[tokio::test]
async fn elicitation_capability_is_declared_only_with_a_handler() {
    for gate in [Gate::Open, Gate::LegacyOnly] {
        let server = spawn_http(ElicitServer::new(), gate).await;
        for (handler, expected) in [
            (None, "false"),
            (
                Some(ScriptedHandler::new(McpElicitationResponse::Decline)),
                "true",
            ),
        ] {
            let mut mcp_config = config("caps", http_transport(server.address));
            if let Some(handler) = handler {
                mcp_config = mcp_config.with_elicitation_handler(handler);
            }
            let conn = McpConnection::connect(mcp_config, None)
                .await
                .expect("connect");
            let declared = conn
                .call_tool("client_caps", json!({}))
                .await
                .expect("client_caps call");
            assert_eq!(text_of(&declared), expected);
            conn.shutdown().await;
        }
        server.stop().await;
    }
}

#[tokio::test]
async fn server_elicitation_round_trips_accept_decline_and_cancel() {
    let server = spawn_http(ElicitServer::new(), Gate::LegacyOnly).await;
    let cases = [
        (
            McpElicitationResponse::Accept(json!({ "choice": "allow" })),
            json!({ "action": "accept", "content": { "choice": "allow" } }),
        ),
        (
            McpElicitationResponse::Decline,
            json!({ "action": "decline" }),
        ),
        (
            McpElicitationResponse::Cancel,
            json!({ "action": "cancel" }),
        ),
    ];

    for (response, expected) in cases {
        let handler = ScriptedHandler::new(response);
        let conn = McpConnection::connect(
            config("google", http_transport(server.address))
                .with_elicitation_handler(handler.clone()),
            None,
        )
        .await
        .expect("connect with handler");
        let result = conn
            .call_tool("confirm", json!({}))
            .await
            .expect("confirm call");
        assert_eq!(answer_of(&result), expected);

        let seen = handler.seen();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].server, "google");
        assert_eq!(seen[0].tool, None);
        assert_eq!(seen[0].message, APPROVAL_MESSAGE);
        assert_eq!(seen[0].requested_schema, approval_schema());
        conn.shutdown().await;
    }

    server.stop().await;
}

#[tokio::test]
async fn server_elicitation_without_handler_is_declined_as_before() {
    let server = spawn_http(ElicitServer::new(), Gate::LegacyOnly).await;
    let conn = McpConnection::connect(config("plain", http_transport(server.address)), None)
        .await
        .expect("connect without handler");
    let result = conn
        .call_tool("confirm", json!({}))
        .await
        .expect("confirm call");
    assert_eq!(answer_of(&result), json!({ "action": "decline" }));
    conn.shutdown().await;
    server.stop().await;
}

#[tokio::test]
async fn input_required_round_trips_through_the_handler() {
    let cases = [
        (
            McpElicitationResponse::Accept(json!({ "choice": "allow" })),
            json!({ "action": "accept", "content": { "choice": "allow" } }),
        ),
        (
            McpElicitationResponse::Decline,
            json!({ "action": "decline" }),
        ),
        (
            McpElicitationResponse::Cancel,
            json!({ "action": "cancel" }),
        ),
    ];

    for (response, expected) in cases {
        let handler = ScriptedHandler::new(response);
        let conn = mrtr_connection("google", Some(handler.clone())).await;
        let result = conn
            .call_tool("mrtr_confirm", json!({}))
            .await
            .expect("input_required call completes after the handler answers");
        assert_eq!(answer_of(&result), expected);

        let seen = handler.seen();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].server, "google");
        assert_eq!(seen[0].tool.as_deref(), Some("mrtr_confirm"));
        assert_eq!(seen[0].message, APPROVAL_MESSAGE);
        assert_eq!(seen[0].requested_schema, approval_schema());
        conn.shutdown().await;
    }
}

#[tokio::test]
async fn input_required_without_handler_is_typed_and_resumable() {
    let conn = mrtr_connection("google", None).await;
    let error = conn
        .call_tool("mrtr_confirm", json!({}))
        .await
        .expect_err("input_required without a handler must reach the caller");
    let McpError::InputRequired {
        server,
        tool,
        input,
    } = error
    else {
        panic!("expected McpError::InputRequired, got {error:?}");
    };
    assert_eq!(server, "google");
    assert_eq!(tool, "mrtr_confirm");
    assert_eq!(input.request_state.as_deref(), Some("state-1"));
    let elicitation = input
        .elicitations
        .get(APPROVAL_KEY)
        .expect("approval elicitation");
    assert_eq!(elicitation.message, APPROVAL_MESSAGE);
    assert_eq!(elicitation.requested_schema, approval_schema());
    assert_eq!(elicitation.tool.as_deref(), Some("mrtr_confirm"));

    let responses = BTreeMap::from([(
        APPROVAL_KEY.to_string(),
        McpElicitationResponse::Accept(json!({ "choice": "allow" })),
    )]);
    let result = conn
        .call_tool_with_input("mrtr_confirm", json!({}), input.request_state, responses)
        .await
        .expect("resumed call completes");
    assert_eq!(
        answer_of(&result),
        json!({ "action": "accept", "content": { "choice": "allow" } })
    );
    conn.shutdown().await;
}

#[tokio::test]
async fn structured_content_is_exposed_in_details() {
    let conn = mrtr_connection("people", None).await;
    let result = conn
        .call_tool("profile", json!({}))
        .await
        .expect("profile call");
    let expected = json!({ "email": "ada@example.com", "verified": true });
    assert_eq!(result.details, json!({ "structured_content": expected }));
    assert_eq!(
        serde_json::from_str::<Value>(&text_of(&result)).expect("text block keeps the JSON"),
        expected
    );
    conn.shutdown().await;

    let plain = common::spawn_mock_connection("plain", None, vec![]).await;
    let result = plain
        .call_tool("echo", json!({ "text": "hi" }))
        .await
        .expect("echo call");
    assert_eq!(result.details, Value::Null);
    plain.shutdown().await;
}

struct StaticResolver;

impl CredentialResolver for StaticResolver {
    fn resolve(&self, _key: &str) -> CredentialFuture<'_, ResolvedCredential> {
        Box::pin(async { Ok(ResolvedCredential::Bearer("token".into())) })
    }
}

#[tokio::test]
async fn throttled_tool_call_exposes_status_and_retry_after() {
    let server = spawn_http(
        common::MockMcpServer::from_config(&common::MockServerConfig::empty()),
        Gate::Throttle,
    )
    .await;

    let plain = McpConnection::connect(config("plain", http_transport(server.address)), None)
        .await
        .expect("connect");
    let resolver_backed = McpConnection::connect_with_resolver(
        config(
            "resolver",
            McpTransport::StreamableHttp {
                url: format!("http://{}/mcp", server.address),
                bearer_token: None,
                bearer_auth: Some(SseBearerAuth::new("key", CredentialType::Bearer)),
                headers: HashMap::new(),
            },
        ),
        Some(Arc::new(StaticResolver)),
        None,
    )
    .await
    .expect("connect with resolver");

    for conn in [&plain, &resolver_backed] {
        let error = conn
            .call_tool("echo", json!({ "text": "hi" }))
            .await
            .expect_err("throttled call fails");
        assert_eq!(error.http_status(), Some(429), "{error:?}");
        assert_eq!(error.retry_after(), Some("17"), "{error:?}");
    }

    let not_http = McpError::DuplicateServerName { name: "x".into() };
    assert_eq!(not_http.http_status(), None);
    assert_eq!(not_http.retry_after(), None);

    plain.shutdown().await;
    resolver_backed.shutdown().await;
    server.stop().await;
}

struct PendingHandler {
    asked: tokio::sync::Notify,
}

impl McpElicitationHandler for PendingHandler {
    fn elicit(&self, _request: McpElicitation) -> McpElicitationFuture<'_> {
        self.asked.notify_one();
        Box::pin(std::future::pending())
    }
}

#[tokio::test]
async fn pending_elicitation_is_cancelled_with_the_tool_call() {
    let handler = Arc::new(PendingHandler {
        asked: tokio::sync::Notify::new(),
    });
    let (client_stream, server_stream) = tokio::io::duplex(16 * 1024);
    tokio::spawn(async move {
        if let Ok(service) = ElicitServer::new().serve(server_stream).await {
            let _ = service.waiting().await;
        }
    });
    let client = ClientConfig::default()
        .serve_with_lifecycle(
            client_stream,
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .expect("2026-07-28 client should connect");
    let conn = Arc::new(
        McpConnection::from_service(
            config("google", stdio_placeholder()).with_elicitation_handler(handler.clone()),
            McpServiceHandle::from_rmcp(client),
            None,
        )
        .await
        .expect("mrtr connection should succeed"),
    );
    let info = conn
        .discovered_tools
        .iter()
        .find(|tool| tool.name == "mrtr_confirm")
        .expect("mrtr_confirm advertised")
        .clone();
    let tool = swink_agent_mcp::McpTool::new(&info, None, "google", false, Arc::clone(&conn));

    let cancel = CancellationToken::new();
    let call = {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            swink_agent::AgentTool::execute(
                &tool,
                "call-1",
                json!({}),
                cancel,
                None,
                Arc::new(std::sync::RwLock::new(swink_agent::SessionState::default())),
                None,
            )
            .await
        })
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), handler.asked.notified())
        .await
        .expect("handler is asked");
    cancel.cancel();
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), call)
        .await
        .expect("cancellation ends the call")
        .expect("call task joins");
    assert!(result.is_error);
    assert!(text_of(&result).contains("cancelled"));
    conn.shutdown().await;
}

#[tokio::test]
async fn connect_with_handler_answers_input_required() {
    let server = spawn_http(ElicitServer::new(), Gate::Open).await;
    let handler =
        ScriptedHandler::new(McpElicitationResponse::Accept(json!({ "choice": "allow" })));
    let conn = McpConnection::connect(
        config("google", http_transport(server.address)).with_elicitation_handler(handler.clone()),
        None,
    )
    .await
    .expect("connect with handler");
    let result = conn
        .call_tool("mrtr_confirm", json!({}))
        .await
        .expect("input_required call completes");
    assert_eq!(
        answer_of(&result),
        json!({ "action": "accept", "content": { "choice": "allow" } })
    );
    assert_eq!(handler.seen().len(), 1);
    conn.shutdown().await;
    server.stop().await;
}

#[tokio::test]
async fn server_error_code_is_exposed() {
    let conn = mrtr_connection("google", None).await;
    let error = conn
        .call_tool("blocked", json!({}))
        .await
        .expect_err("blocked call fails");
    assert_eq!(error.json_rpc_code(), Some(-32021), "{error:?}");
    assert_eq!(error.http_status(), None);
    assert_eq!(
        McpError::DuplicateServerName { name: "x".into() }.json_rpc_code(),
        None
    );
    conn.shutdown().await;
}

#[tokio::test]
async fn resolver_backed_connection_with_handler_answers_input_required() {
    let server = spawn_http(ElicitServer::new(), Gate::RecordToolCallHeaders).await;
    let handler =
        ScriptedHandler::new(McpElicitationResponse::Accept(json!({ "choice": "allow" })));
    let conn = McpConnection::connect_with_resolver(
        config(
            "google",
            McpTransport::StreamableHttp {
                url: format!("http://{}/mcp", server.address),
                bearer_token: None,
                bearer_auth: Some(SseBearerAuth::new("key", CredentialType::Bearer)),
                headers: HashMap::new(),
            },
        )
        .with_elicitation_handler(handler.clone()),
        Some(Arc::new(StaticResolver)),
        None,
    )
    .await
    .expect("connect with resolver and handler");
    let result = conn
        .call_tool("mrtr_confirm", json!({}))
        .await
        .expect("input_required call completes");
    assert_eq!(
        answer_of(&result),
        json!({ "action": "accept", "content": { "choice": "allow" } })
    );
    assert_eq!(handler.seen().len(), 1);

    let seen = TOOL_CALL_HEADERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    assert_eq!(seen.len(), 2, "first call and the resend: {seen:?}");
    for (method, name, authorization) in seen {
        assert_eq!(method.as_deref(), Some("tools/call"));
        assert_eq!(name.as_deref(), Some("mrtr_confirm"));
        assert_eq!(authorization.as_deref(), Some("Bearer token"));
    }
    conn.shutdown().await;
    server.stop().await;
}
