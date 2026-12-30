//! Manager tests for MCP integration (T019, T020, T021).

use crate::common;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use rmcp::ServerHandler;
use rmcp::model::{ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use serde_json::json;
use swink_agent::AgentEvent;
use swink_agent_mcp::{McpError, McpManager, McpServerConfig, McpToolInfo, McpTransport};
use tokio::sync::{Notify, mpsc::unbounded_channel};

/// T019: Connect to two mock servers with prefixes, verify tools are prefixed
/// correctly (`prefix_toolname`).
#[tokio::test]
async fn two_servers_with_prefixes_produce_prefixed_tools() {
    let conn_a = common::spawn_mock_connection("server-a", Some("db"), vec![]).await;
    let conn_b = common::spawn_mock_connection("server-b", Some("fs"), vec![]).await;

    let manager =
        McpManager::from_connections(vec![conn_a, conn_b]).expect("no collision with prefixes");

    let tools = manager.tools();
    let names: Vec<String> = tools.iter().map(|t| t.name().to_string()).collect();

    // Both mock servers expose the "echo" tool via the #[tool] macro.
    assert!(
        names.contains(&"db_echo".to_string()),
        "should have db_echo, got: {names:?}"
    );
    assert!(
        names.contains(&"fs_echo".to_string()),
        "should have fs_echo, got: {names:?}"
    );
    assert_eq!(
        names.len(),
        2,
        "should have exactly 2 tools, got: {names:?}"
    );
}

/// T020: Connect to three servers where one fails, verify other two servers'
/// tools are available.
#[tokio::test]
async fn partial_failure_still_discovers_tools_from_healthy_servers() {
    let configs = vec![
        // This server will fail — nonexistent command.
        McpServerConfig::new(
            "broken-server",
            McpTransport::Stdio {
                command: "/tmp/definitely-not-a-real-mcp-server-xyz-12345".into(),
                args: vec![],
                env: HashMap::default(),
            },
        )
        .with_tool_prefix("broken")
        .with_requires_approval(false),
    ];

    let mut manager = McpManager::new(configs);
    // connect_all should succeed even though the server fails to connect.
    let result = manager.connect_all().await;
    assert!(
        result.is_ok(),
        "connect_all should not fail on partial errors"
    );

    // No tools from the broken server.
    let tools = manager.tools();
    assert!(
        tools.is_empty(),
        "broken server should not contribute tools"
    );

    // Now test with a mix: two healthy mock connections + the failed one.
    let conn_a = common::spawn_mock_connection("healthy-a", Some("a"), vec![]).await;
    let conn_b = common::spawn_mock_connection("healthy-b", Some("b"), vec![]).await;

    let manager = McpManager::from_connections(vec![conn_a, conn_b])
        .expect("no collision with different prefixes");

    let tools = manager.tools();
    let names: Vec<String> = tools.iter().map(|t| t.name().to_string()).collect();
    assert_eq!(
        names.len(),
        2,
        "should have tools from both healthy servers"
    );
    assert!(names.contains(&"a_echo".to_string()));
    assert!(names.contains(&"b_echo".to_string()));
}

/// T021: Connect two servers without prefixes that have the same tool name,
/// verify `McpError::ToolNameCollision`.
#[tokio::test]
async fn same_tool_name_without_prefix_causes_collision() {
    let conn_a = common::spawn_mock_connection("server-a", None, vec![]).await;
    let conn_b = common::spawn_mock_connection("server-b", None, vec![]).await;

    // Both expose "echo" without prefix — collision.
    let result = McpManager::from_connections(vec![conn_a, conn_b]);
    assert!(result.is_err(), "should detect tool name collision");

    let err = result.unwrap_err();
    let err_msg = err.to_string();
    assert!(
        err_msg.contains("echo"),
        "error should mention the colliding tool name, got: {err_msg}"
    );
    assert!(
        err_msg.contains("server-a") || err_msg.contains("server-b"),
        "error should mention at least one server name, got: {err_msg}"
    );
}

#[test]
fn sanitized_tool_name_collision_is_detected() {
    let mut conn_a = swink_agent_mcp::McpConnection::disconnected(mock_config("server-a"));
    conn_a.discovered_tools = vec![mock_tool("read.file")];

    let mut conn_b = swink_agent_mcp::McpConnection::disconnected(mock_config("server-b"));
    conn_b.discovered_tools = vec![mock_tool("read-file")];

    let err = McpManager::from_connections(vec![conn_a, conn_b]).expect_err("collision expected");
    let err_msg = err.to_string();
    assert!(
        err_msg.contains("read_file"),
        "sanitized colliding name should be reported, got: {err_msg}"
    );
}

#[tokio::test]
async fn connect_all_rejects_duplicate_server_names_before_connecting() {
    let mut manager = McpManager::new(vec![
        McpServerConfig::new(
            "duplicate",
            McpTransport::Stdio {
                command: "missing-command-a".into(),
                args: vec![],
                env: HashMap::default(),
            },
        )
        .with_tool_prefix("a"),
        McpServerConfig::new(
            "duplicate",
            McpTransport::Stdio {
                command: "missing-command-b".into(),
                args: vec![],
                env: HashMap::default(),
            },
        )
        .with_tool_prefix("b"),
    ]);

    let result = manager.connect_all().await;
    let err =
        result.expect_err("duplicate server names should be rejected even when prefixes differ");
    assert!(
        matches!(err, McpError::DuplicateServerName { ref name } if name == "duplicate"),
        "expected duplicate server name error, got: {err}"
    );
}

#[test]
fn from_connections_rejects_duplicate_server_names() {
    let conn_a = swink_agent_mcp::McpConnection::disconnected(mock_config("duplicate"));
    let conn_b = swink_agent_mcp::McpConnection::disconnected(mock_config("duplicate"));

    let err = McpManager::from_connections(vec![conn_a, conn_b])
        .expect_err("duplicate server names should be rejected");
    assert!(
        matches!(err, McpError::DuplicateServerName { ref name } if name == "duplicate"),
        "expected duplicate server name error, got: {err}"
    );
}

fn mock_config(server_name: &str) -> McpServerConfig {
    McpServerConfig::new(
        server_name.to_string(),
        McpTransport::Stdio {
            command: "mock".into(),
            args: vec![],
            env: HashMap::default(),
        },
    )
    .with_requires_approval(false)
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

async fn spawn_mock_sse_server(
    session_manager: Arc<LocalSessionManager>,
) -> (
    tokio_util::sync::CancellationToken,
    tokio::task::JoinHandle<()>,
    String,
) {
    let shutdown = tokio_util::sync::CancellationToken::new();
    let mock_cfg = common::MockServerConfig::new(vec![]);
    let server = common::MockMcpServer::from_config(&mock_cfg);
    let service = StreamableHttpService::new(
        move || Ok(server.clone()),
        Arc::clone(&session_manager),
        StreamableHttpServerConfig::default()
            .with_sse_keep_alive(None)
            .with_cancellation_token(shutdown.child_token()),
    );

    let router = Router::new().nest_service("/mcp", service);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener should bind");
    let addr = listener
        .local_addr()
        .expect("listener should expose an address");
    let task = tokio::spawn({
        let shutdown = shutdown.clone();
        async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move { shutdown.cancelled_owned().await })
                .await;
        }
    });

    (shutdown, task, format!("http://{addr}/mcp"))
}

async fn wait_for_session_cleanup(session_manager: &Arc<LocalSessionManager>) {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        if session_manager.sessions.read().await.is_empty() {
            break;
        }

        assert!(
            Instant::now() < deadline,
            "expected SSE sessions to be released after collision rollback"
        );
        tokio::task::yield_now().await;
    }
}

/// Issue #710: `connect_all` must release already-opened sessions when a later
/// tool-name collision aborts discovery.
#[tokio::test]
async fn connect_all_collision_rolls_back_open_sessions() {
    let session_manager_a = Arc::new(LocalSessionManager::default());
    let session_manager_b = Arc::new(LocalSessionManager::default());

    let (shutdown_a, server_a, url_a) = spawn_mock_sse_server(Arc::clone(&session_manager_a)).await;
    let (shutdown_b, server_b, url_b) = spawn_mock_sse_server(Arc::clone(&session_manager_b)).await;

    let mut manager = McpManager::new(vec![
        McpServerConfig::new(
            "collision-a",
            McpTransport::StreamableHttp {
                url: url_a,
                bearer_token: None,
                bearer_auth: None,
                headers: HashMap::default(),
            },
        )
        .with_requires_approval(false),
        McpServerConfig::new(
            "collision-b",
            McpTransport::StreamableHttp {
                url: url_b,
                bearer_token: None,
                bearer_auth: None,
                headers: HashMap::default(),
            },
        )
        .with_requires_approval(false),
    ]);

    let result = manager.connect_all().await;
    assert!(result.is_err(), "same unprefixed tool names should collide");

    let error_text = result
        .expect_err("collision should return an error")
        .to_string();
    assert!(
        error_text.contains("echo"),
        "collision error should mention the duplicated tool, got: {error_text}"
    );
    assert!(
        manager.tools().is_empty(),
        "collision rollback must not retain partially discovered tools"
    );

    wait_for_session_cleanup(&session_manager_a).await;
    wait_for_session_cleanup(&session_manager_b).await;

    shutdown_a.cancel();
    shutdown_b.cancel();
    let _ = server_a.await;
    let _ = server_b.await;
}

#[derive(Clone)]
struct HangingDiscoveryServer;

impl ServerHandler for HangingDiscoveryServer {
    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::default();
        info.instructions = Some("Mock MCP server with hanging discovery".into());
        info.capabilities = ServerCapabilities::builder().enable_tools().build();
        info
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, rmcp::ErrorData> {
        futures::future::pending::<()>().await;
        unreachable!("pending future never resolves")
    }
}

#[derive(Clone)]
struct BlockedDiscoveryServer {
    release: Arc<Notify>,
}

impl ServerHandler for BlockedDiscoveryServer {
    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::default();
        info.instructions = Some("Mock MCP server with externally blocked discovery".into());
        info.capabilities = ServerCapabilities::builder().enable_tools().build();
        info
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, rmcp::ErrorData> {
        self.release.notified().await;
        Ok(ListToolsResult::default())
    }
}

async fn spawn_blocked_discovery_server(
    release: Arc<Notify>,
) -> (
    tokio_util::sync::CancellationToken,
    tokio::task::JoinHandle<()>,
    String,
) {
    let shutdown = tokio_util::sync::CancellationToken::new();
    let service = StreamableHttpService::new(
        move || {
            Ok(BlockedDiscoveryServer {
                release: Arc::clone(&release),
            })
        },
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default()
            .with_sse_keep_alive(None)
            .with_cancellation_token(shutdown.child_token()),
    );

    let router = Router::new().nest_service("/mcp", service);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener should bind");
    let addr = listener
        .local_addr()
        .expect("listener should expose an address");
    let task = tokio::spawn({
        let shutdown = shutdown.clone();
        async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move { shutdown.cancelled_owned().await })
                .await;
        }
    });

    (shutdown, task, format!("http://{addr}/mcp"))
}

async fn spawn_hanging_discovery_server() -> (
    tokio_util::sync::CancellationToken,
    tokio::task::JoinHandle<()>,
    String,
) {
    let shutdown = tokio_util::sync::CancellationToken::new();
    let service = StreamableHttpService::new(
        move || Ok(HangingDiscoveryServer),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default()
            .with_sse_keep_alive(None)
            .with_cancellation_token(shutdown.child_token()),
    );

    let router = Router::new().nest_service("/mcp", service);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener should bind");
    let addr = listener
        .local_addr()
        .expect("listener should expose an address");
    let task = tokio::spawn({
        let shutdown = shutdown.clone();
        async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move { shutdown.cancelled_owned().await })
                .await;
        }
    });

    (shutdown, task, format!("http://{addr}/mcp"))
}

#[tokio::test]
async fn connect_all_starts_later_servers_while_earlier_discovery_is_blocked() {
    let (event_tx, mut event_rx) = unbounded_channel::<AgentEvent>();
    let release_blocked = Arc::new(Notify::new());
    let (blocked_shutdown, blocked_task, blocked_url) =
        spawn_blocked_discovery_server(Arc::clone(&release_blocked)).await;

    let healthy_session_manager = Arc::new(LocalSessionManager::default());
    let (healthy_shutdown, healthy_task, healthy_url) =
        spawn_mock_sse_server(Arc::clone(&healthy_session_manager)).await;

    let mut manager = McpManager::new(vec![
        McpServerConfig::new(
            "blocked-discovery",
            McpTransport::StreamableHttp {
                url: blocked_url,
                bearer_token: None,
                bearer_auth: None,
                headers: HashMap::default(),
            },
        )
        .with_tool_prefix("blocked")
        .with_requires_approval(false),
        McpServerConfig::new(
            "healthy",
            McpTransport::StreamableHttp {
                url: healthy_url,
                bearer_token: None,
                bearer_auth: None,
                headers: HashMap::default(),
            },
        )
        .with_tool_prefix("healthy")
        .with_requires_approval(false),
    ])
    .with_event_tx(event_tx);

    let connect_task = tokio::spawn(async move {
        let result = manager.connect_all().await;
        (manager, result)
    });

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match event_rx.recv().await {
                Some(AgentEvent::McpToolsDiscovered { server_name, .. })
                    if server_name == "healthy" =>
                {
                    break;
                }
                Some(_) => {}
                None => panic!("manager dropped event sender before healthy discovery"),
            }
        }
    })
    .await
    .expect("healthy server discovery should not wait for an earlier blocked server");

    release_blocked.notify_waiters();
    let (mut manager, result) = tokio::time::timeout(Duration::from_secs(10), connect_task)
        .await
        .expect("connect_all should finish once the blocked server is released")
        .expect("connect_all task should not panic");
    result.expect("connect_all should keep healthy server and empty blocked server");

    let names: Vec<String> = manager
        .tools()
        .iter()
        .map(|tool| tool.name().into())
        .collect();
    assert_eq!(names, vec!["healthy_echo".to_string()]);

    manager.shutdown().await;
    wait_for_session_cleanup(&healthy_session_manager).await;

    blocked_shutdown.cancel();
    healthy_shutdown.cancel();
    let _ = blocked_task.await;
    let _ = healthy_task.await;
}

#[tokio::test]
async fn discovery_timeout_skips_hung_server_and_keeps_healthy_tools() {
    let (hanging_shutdown, hanging_task, hanging_url) = spawn_hanging_discovery_server().await;
    let healthy_session_manager = Arc::new(LocalSessionManager::default());
    let (healthy_shutdown, healthy_task, healthy_url) =
        spawn_mock_sse_server(Arc::clone(&healthy_session_manager)).await;

    let mut manager = McpManager::new(vec![
        McpServerConfig::new(
            "hung-discovery",
            McpTransport::StreamableHttp {
                url: hanging_url,
                bearer_token: None,
                bearer_auth: None,
                headers: HashMap::default(),
            },
        )
        .with_tool_prefix("hung")
        .with_requires_approval(false)
        .with_discovery_timeout_ms(50),
        McpServerConfig::new(
            "healthy",
            McpTransport::StreamableHttp {
                url: healthy_url,
                bearer_token: None,
                bearer_auth: None,
                headers: HashMap::default(),
            },
        )
        .with_tool_prefix("healthy")
        .with_requires_approval(false)
        // Generous on purpose: this budget only guards genuine hangs. Real
        // HTTP against the local mock server has exceeded 500ms under
        // full-suite load, flaking the test by skipping the healthy server
        // (#1160).
        .with_discovery_timeout_ms(10_000),
    ]);

    let start = Instant::now();
    manager
        .connect_all()
        .await
        .expect("healthy server should still connect");
    let elapsed = start.elapsed();

    let names: Vec<String> = manager
        .tools()
        .iter()
        .map(|tool| tool.name().into())
        .collect();
    assert_eq!(names, vec!["healthy_echo".to_string()]);
    // Bounds bootstrap against an *unapplied* hung-server timeout, which
    // would otherwise pend forever. Connects run sequentially, so `elapsed`
    // includes the healthy server's real latency — observed up to ~8s on a
    // loaded machine (#1160); the margin must tolerate that while still
    // failing fast when the timeout machinery is broken.
    assert!(
        elapsed < Duration::from_secs(30),
        "discovery timeout should keep bootstrap bounded, elapsed: {elapsed:?}"
    );

    manager.shutdown().await;
    wait_for_session_cleanup(&healthy_session_manager).await;

    hanging_shutdown.cancel();
    healthy_shutdown.cancel();
    let _ = hanging_task.await;
    let _ = healthy_task.await;
}

#[tokio::test]
async fn default_discovery_timeout_skips_hung_server_and_keeps_healthy_tools() {
    let (hanging_shutdown, hanging_task, hanging_url) = spawn_hanging_discovery_server().await;
    let healthy_session_manager = Arc::new(LocalSessionManager::default());
    let (healthy_shutdown, healthy_task, healthy_url) =
        spawn_mock_sse_server(Arc::clone(&healthy_session_manager)).await;

    let mut manager = McpManager::new(vec![
        McpServerConfig::new(
            "hung-discovery-default",
            McpTransport::StreamableHttp {
                url: hanging_url,
                bearer_token: None,
                bearer_auth: None,
                headers: HashMap::default(),
            },
        )
        .with_tool_prefix("hung")
        .with_requires_approval(false),
        McpServerConfig::new(
            "healthy-default",
            McpTransport::StreamableHttp {
                url: healthy_url,
                bearer_token: None,
                bearer_auth: None,
                headers: HashMap::default(),
            },
        )
        .with_tool_prefix("healthy")
        .with_requires_approval(false),
    ]);

    tokio::time::timeout(Duration::from_secs(10), manager.connect_all())
        .await
        .expect("default discovery timeout should keep bootstrap bounded")
        .expect("healthy server should still connect");

    let names: Vec<String> = manager
        .tools()
        .iter()
        .map(|tool| tool.name().into())
        .collect();
    assert_eq!(names, vec!["healthy_echo".to_string()]);

    manager.shutdown().await;
    wait_for_session_cleanup(&healthy_session_manager).await;

    hanging_shutdown.cancel();
    healthy_shutdown.cancel();
    let _ = hanging_task.await;
    let _ = healthy_task.await;
}

/// Spec 046 T026: the manager resumes a pending call on the server it names.
#[tokio::test]
async fn manager_resumes_a_pending_call_by_server_name() {
    use swink_agent_mcp::{ElicitationResponse, PendingToolCall, ToolCallOutcome};

    let (connection, calls) = common::spawn_pause_connection("gmail", None).await;
    let ToolCallOutcome::InputRequired(pending) = connection
        .call_tool_once("send", json!({"to": "dana@example.com"}))
        .await
        .unwrap()
    else {
        panic!("expected a paused call");
    };
    let manager = McpManager::from_connections(vec![connection]).unwrap();
    let answer = ElicitationResponse::Accept(
        std::iter::once(("approval_choice".to_string(), json!("ALLOW_ONCE"))).collect(),
    );

    let outcome = manager
        .resume_tool_call(
            &pending,
            HashMap::from([("approval_choice".to_string(), answer.clone())]),
        )
        .await
        .unwrap();

    assert!(matches!(outcome, ToolCallOutcome::Complete(_)));
    assert_eq!(calls.lock().unwrap().len(), 2);

    let mut elsewhere: serde_json::Value = serde_json::to_value(&pending).unwrap();
    elsewhere["server_name"] = json!("drive");
    let elsewhere: PendingToolCall = serde_json::from_value(elsewhere).unwrap();
    let error = manager
        .resume_tool_call(
            &elsewhere,
            HashMap::from([("approval_choice".to_string(), answer)]),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&error, McpError::ToolCallFailed { server, .. } if server == "drive"),
        "{error}"
    );
    assert_eq!(calls.lock().unwrap().len(), 2);
}
