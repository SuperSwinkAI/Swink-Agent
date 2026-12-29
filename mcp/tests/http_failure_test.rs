//! HTTP failure detail tests (spec 046: US5).

use crate::common;

use std::collections::HashMap;
use std::sync::Arc;

use serde_json::json;
use swink_agent::CredentialType;
use swink_agent_mcp::{
    HttpFailure, McpConnection, McpProtocol, McpServerConfig, McpTransport, SseBearerAuth,
};

const TOKEN: &str = "secret-token-xyz";

async fn connections() -> Vec<McpConnection> {
    let (url, _seen, _calls) = common::spawn_http_pause_server().await;
    let url = format!("{url}?key=query-secret");
    let config = |bearer_auth| {
        McpServerConfig::new(
            "gmail",
            McpTransport::StreamableHttp {
                url: url.clone(),
                bearer_token: None,
                bearer_auth,
                headers: HashMap::new(),
            },
        )
        .with_protocol(McpProtocol::Stateless)
    };
    vec![
        McpConnection::connect(config(None), None).await.unwrap(),
        McpConnection::connect_with_resolver(
            config(Some(SseBearerAuth::new(
                "gmail-token",
                CredentialType::Bearer,
            ))),
            Some(Arc::new(common::FixedBearer(TOKEN))),
            None,
        )
        .await
        .unwrap(),
    ]
}

async fn failure_of(connection: &McpConnection, tool: &str) -> Option<HttpFailure> {
    let error = connection.call_tool(tool, json!({})).await.unwrap_err();
    let printed = format!("{error} {error:?}");
    assert!(!printed.contains(TOKEN), "{printed}");
    assert!(!printed.contains("query-secret"), "{printed}");
    error.http_failure()
}

#[tokio::test]
async fn throttled_and_server_errors_expose_status_and_retry_after() {
    for connection in connections().await {
        let throttled = failure_of(&connection, "t429").await.expect("429 detail");
        assert_eq!(throttled.status, 429);
        assert_eq!(throttled.retry_after.as_deref(), Some("7"));
        assert_eq!(throttled.www_authenticate, None);

        let unavailable = failure_of(&connection, "t503").await.expect("503 detail");
        assert_eq!(unavailable.status, 503);
        assert_eq!(unavailable.retry_after, None);
    }
}

#[tokio::test]
async fn auth_rejections_expose_status_and_challenge() {
    for connection in connections().await {
        let unauthorized = failure_of(&connection, "t401").await.expect("401 detail");
        assert_eq!(unauthorized.status, 401);
        assert_eq!(
            unauthorized.www_authenticate.as_deref(),
            Some("Bearer error=\"invalid_token\"")
        );

        let forbidden = failure_of(&connection, "t403").await.expect("403 detail");
        assert_eq!(forbidden.status, 403);
        assert_eq!(
            forbidden.www_authenticate.as_deref(),
            Some("Bearer error=\"insufficient_scope\", scope=\"mail.send\"")
        );
        assert_eq!(forbidden.retry_after, None);
    }
}

#[tokio::test]
async fn other_failures_expose_no_http_detail() {
    for connection in connections().await {
        assert_eq!(failure_of(&connection, "t400").await, None);
    }

    let disconnected = McpConnection::disconnected(McpServerConfig::new(
        "local",
        McpTransport::Stdio {
            command: "mock".into(),
            args: vec![],
            env: HashMap::new(),
        },
    ));
    let error = disconnected.call_tool("echo", json!({})).await.unwrap_err();
    assert_eq!(error.http_failure(), None);
}

#[tokio::test]
async fn rejected_connect_exposes_http_detail() {
    let (url, _seen, _calls) = common::spawn_http_pause_server().await;
    let config = |query: &str, bearer_auth| {
        McpServerConfig::new(
            "gmail",
            McpTransport::StreamableHttp {
                url: format!("{url}?{query}"),
                bearer_token: None,
                bearer_auth,
                headers: HashMap::new(),
            },
        )
        .with_protocol(McpProtocol::Stateless)
    };
    let auth = || Some(SseBearerAuth::new("gmail-token", CredentialType::Bearer));

    let plain_401 = McpConnection::connect(config("connect=401", None), None)
        .await
        .unwrap_err();
    let plain_429 = McpConnection::connect(config("connect=429", None), None)
        .await
        .unwrap_err();
    let resolver_401 = McpConnection::connect_with_resolver(
        config("connect=401", auth()),
        Some(Arc::new(common::FixedBearer(TOKEN))),
        None,
    )
    .await
    .unwrap_err();
    let resolver_429 = McpConnection::connect_with_resolver(
        config("connect=429", auth()),
        Some(Arc::new(common::FixedBearer(TOKEN))),
        None,
    )
    .await
    .unwrap_err();

    for error in [&plain_401, &resolver_401] {
        let failure = error.http_failure().expect("401 detail");
        assert_eq!(failure.status, 401);
        assert_eq!(
            failure.www_authenticate.as_deref(),
            Some("Bearer error=\"invalid_token\"")
        );
    }
    for error in [&plain_429, &resolver_429] {
        let failure = error.http_failure().expect("429 detail");
        assert_eq!(failure.status, 429);
        assert_eq!(failure.retry_after.as_deref(), Some("7"));
    }
}
