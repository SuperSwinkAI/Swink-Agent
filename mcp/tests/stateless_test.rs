//! Stateless protocol tests (spec 046: US6, and the manager handler of US1).

use crate::common;

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use swink_agent::{CredentialType, SessionState};
use swink_agent_mcp::{
    ElicitationHandler, ElicitationRequest, ElicitationResponse, McpConnection, McpManager,
    McpProtocol, McpServerConfig, McpTransport, SseBearerAuth,
};
use tokio_util::sync::CancellationToken;

fn http_config(url: &str, bearer_auth: Option<SseBearerAuth>) -> McpServerConfig {
    McpServerConfig::new(
        "gmail",
        McpTransport::StreamableHttp {
            url: url.to_string(),
            bearer_token: None,
            bearer_auth,
            headers: HashMap::from([("Accept-Language".to_string(), "es-419".to_string())]),
        },
    )
    .with_requires_approval(false)
}

fn assert_stateless_requests(
    seen: &common::SeenRequests,
    expect_elicitation: bool,
    client: (&str, &str),
) {
    let seen = seen.lock().unwrap().clone();
    let methods: Vec<_> = seen.iter().map(|request| request.method.as_str()).collect();
    assert!(!methods.contains(&"initialize"), "{methods:?}");
    assert!(methods.contains(&"server/discover"), "{methods:?}");
    assert!(methods.contains(&"tools/list"), "{methods:?}");
    assert!(methods.contains(&"tools/call"), "{methods:?}");
    for request in &seen {
        assert_eq!(request.headers.get("mcp-method"), Some(&request.method));
        assert_eq!(
            request
                .headers
                .get("mcp-protocol-version")
                .map(String::as_str),
            Some("2026-07-28")
        );
        assert_eq!(
            request.headers.get("accept-language").map(String::as_str),
            Some("es-419")
        );
        assert_eq!(
            request.meta["io.modelcontextprotocol/protocolVersion"],
            json!("2026-07-28")
        );
        assert_eq!(
            request.meta["io.modelcontextprotocol/clientInfo"],
            json!({"name": client.0, "version": client.1})
        );
        let elicitation =
            &request.meta["io.modelcontextprotocol/clientCapabilities"]["elicitation"];
        if expect_elicitation {
            assert_eq!(*elicitation, json!({"form": {}}));
        } else {
            assert!(elicitation.is_null(), "{elicitation}");
        }
        if request.method == "tools/call" {
            assert_eq!(
                request.headers.get("mcp-name").map(String::as_str),
                Some("plain")
            );
        }
    }
}

#[tokio::test]
async fn stateless_connection_sends_headers_and_per_request_metadata() {
    let (url, seen, _calls) = common::spawn_http_pause_server().await;
    let config = http_config(&url, None)
        .with_protocol(McpProtocol::Stateless)
        .with_form_elicitation(true)
        .with_client_info("My Agent", "1.2.3");

    let connection = McpConnection::connect(config, None).await.unwrap();
    assert_eq!(connection.discovered_tools.len(), common::PAUSE_TOOLS.len());
    let result = connection.call_tool("plain", json!({})).await.unwrap();

    assert!(!result.is_error);
    assert_stateless_requests(&seen, true, ("My Agent", "1.2.3"));
}

#[tokio::test]
async fn stateless_connection_through_a_credential_resolver_sends_the_same() {
    let (url, seen, _calls) = common::spawn_http_pause_server().await;
    let config = http_config(
        &url,
        Some(SseBearerAuth::new("gmail-token", CredentialType::Bearer)),
    )
    .with_protocol(McpProtocol::Stateless);

    let connection = McpConnection::connect_with_resolver(
        config,
        Some(Arc::new(common::FixedBearer("resolved-token"))),
        None,
    )
    .await
    .unwrap();
    connection.call_tool("plain", json!({})).await.unwrap();

    assert_stateless_requests(&seen, false, ("swink-agent-mcp", env!("CARGO_PKG_VERSION")));
    for request in seen.lock().unwrap().iter() {
        assert_eq!(
            request.headers.get("authorization").map(String::as_str),
            Some("Bearer resolved-token")
        );
    }
}

#[tokio::test]
async fn auto_uses_the_stateless_protocol_when_the_server_speaks_it() {
    let (url, seen, _calls) = common::spawn_http_pause_server().await;

    let connection = McpConnection::connect(
        http_config(&url, None).with_protocol(McpProtocol::Auto),
        None,
    )
    .await
    .unwrap();
    connection.call_tool("plain", json!({})).await.unwrap();

    let methods: Vec<_> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|request| request.method.clone())
        .collect();
    assert!(!methods.contains(&"initialize".to_string()), "{methods:?}");
}

#[tokio::test]
async fn auto_falls_back_to_the_handshake_on_a_legacy_server() {
    use rmcp::transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    };

    #[derive(Clone)]
    struct LegacyServer(common::MockMcpServer);

    impl rmcp::ServerHandler for LegacyServer {
        fn get_info(&self) -> rmcp::model::ServerConfig {
            self.0.get_info()
        }

        async fn discover(
            &self,
            _context: rmcp::service::RequestContext<rmcp::service::RoleServer>,
        ) -> Result<rmcp::model::DiscoverResult, rmcp::ErrorData> {
            Err(rmcp::ErrorData::new(
                rmcp::model::ErrorCode::METHOD_NOT_FOUND,
                "Method not found",
                None,
            ))
        }

        async fn list_tools(
            &self,
            request: Option<rmcp::model::PaginatedRequestParams>,
            context: rmcp::service::RequestContext<rmcp::service::RoleServer>,
        ) -> Result<rmcp::model::ListToolsResult, rmcp::ErrorData> {
            self.0.list_tools(request, context).await
        }
    }

    let server = LegacyServer(common::MockMcpServer::from_config(
        &common::MockServerConfig::empty(),
    ));
    let service: StreamableHttpService<LegacyServer, LocalSessionManager> =
        StreamableHttpService::new(
            move || Ok(server.clone()),
            Arc::default(),
            StreamableHttpServerConfig::default(),
        );
    let router = axum::Router::new().route_service("/mcp", service);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });

    let connection = McpConnection::connect(
        http_config(&format!("http://{address}/mcp"), None).with_protocol(McpProtocol::Auto),
        None,
    )
    .await
    .unwrap();

    assert_eq!(connection.discovered_tools.len(), 1);
    assert_eq!(connection.discovered_tools[0].name, "echo");
}

struct CountingHandler(AtomicUsize);

impl ElicitationHandler for CountingHandler {
    fn elicit(
        &self,
        request: ElicitationRequest,
        _cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<ElicitationResponse, String>> + Send + '_>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let field = &request.fields[0];
        let response = ElicitationResponse::Accept(
            std::iter::once((field.name.clone(), json!(field.choices[0].value))).collect(),
        );
        Box::pin(async move { Ok(response) })
    }
}

#[tokio::test]
async fn manager_handler_turns_elicitation_on_and_answers() {
    let (url, seen, calls) = common::spawn_http_pause_server().await;
    let handler = Arc::new(CountingHandler(AtomicUsize::new(0)));
    let mut manager = McpManager::new(vec![
        http_config(&url, None).with_protocol(McpProtocol::Stateless),
    ])
    .with_elicitation_handler(handler.clone());

    manager.connect_all().await.unwrap();
    let tool = manager
        .tools()
        .into_iter()
        .find(|tool| tool.name() == "send")
        .expect("send tool");
    let result = tool
        .execute(
            "call-1",
            json!({"to": "dana@example.com"}),
            CancellationToken::new(),
            None,
            Arc::new(std::sync::RwLock::new(SessionState::default())),
            None,
        )
        .await;

    assert!(!result.is_error, "{result:?}");
    assert_eq!(handler.0.load(Ordering::SeqCst), 1);
    assert_eq!(calls.lock().unwrap().len(), 2);
    let seen = seen.lock().unwrap();
    assert_eq!(
        seen[0].meta["io.modelcontextprotocol/clientCapabilities"]["elicitation"],
        json!({"form": {}})
    );
}

#[derive(Clone)]
struct AskingLegacyServer;

impl rmcp::ServerHandler for AskingLegacyServer {
    fn get_info(&self) -> rmcp::model::ServerConfig {
        rmcp::model::ServerConfig::new(
            rmcp::model::ServerCapabilities::builder()
                .enable_tools()
                .build(),
        )
    }

    async fn discover(
        &self,
        _context: rmcp::service::RequestContext<rmcp::service::RoleServer>,
    ) -> Result<rmcp::model::DiscoverResult, rmcp::ErrorData> {
        Err(rmcp::ErrorData::new(
            rmcp::model::ErrorCode::METHOD_NOT_FOUND,
            "Method not found",
            None,
        ))
    }

    async fn list_tools(
        &self,
        _request: Option<rmcp::model::PaginatedRequestParams>,
        _context: rmcp::service::RequestContext<rmcp::service::RoleServer>,
    ) -> Result<rmcp::model::ListToolsResult, rmcp::ErrorData> {
        let schema: Arc<rmcp::model::JsonObject> =
            Arc::new(serde_json::from_value(json!({"type": "object"})).unwrap());
        Ok(rmcp::model::ListToolsResult::with_all_items(vec![
            rmcp::model::Tool::new("ask", "ask", schema),
        ]))
    }

    async fn call_tool(
        &self,
        _request: rmcp::model::CallToolRequestParams,
        context: rmcp::service::RequestContext<rmcp::service::RoleServer>,
    ) -> Result<rmcp::model::CallToolResponse, rmcp::ErrorData> {
        let text = if context.peer.supported_elicitation_modes().is_empty() {
            "not asked".to_string()
        } else {
            let params = serde_json::from_value(json!({
                "mode": "form",
                "message": "Send?",
                "requestedSchema": {"type": "object", "properties": {
                    "approval_choice": {"type": "string", "enum": ["ALLOW_ONCE"]}
                }}
            }))
            .unwrap();
            let answer = context.peer.create_elicitation(params).await;
            format!("asked: {answer:?}")
        };
        Ok(
            rmcp::model::CallToolResult::success(vec![rmcp::model::ContentBlock::text(text)])
                .into(),
        )
    }
}

#[tokio::test]
async fn a_handshake_connection_never_lets_the_library_answer_a_form() {
    use rmcp::transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    };

    let service: StreamableHttpService<AskingLegacyServer, LocalSessionManager> =
        StreamableHttpService::new(
            || Ok(AskingLegacyServer),
            Arc::default(),
            StreamableHttpServerConfig::default(),
        );
    let router = axum::Router::new().route_service("/mcp", service);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let url = format!("http://{address}/mcp");

    for protocol in [McpProtocol::Legacy, McpProtocol::Auto] {
        let handler = Arc::new(CountingHandler(AtomicUsize::new(0)));
        let mut manager = McpManager::new(vec![http_config(&url, None).with_protocol(protocol)])
            .with_elicitation_handler(handler.clone());
        manager.connect_all().await.unwrap();
        let tool = manager.tools().into_iter().next().expect("ask tool");

        let result = tool
            .execute(
                "call-1",
                json!({}),
                CancellationToken::new(),
                None,
                Arc::new(std::sync::RwLock::new(SessionState::default())),
                None,
            )
            .await;

        let swink_agent::ContentBlock::Text { text } = &result.content[0] else {
            panic!("expected text");
        };
        assert_eq!(text, "not asked", "{protocol:?}");
        assert_eq!(handler.0.load(Ordering::SeqCst), 0);
    }
}
