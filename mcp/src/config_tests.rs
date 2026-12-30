//! Tests for `config`.
#![cfg(test)]

use super::*;

#[test]
fn sse_transport_debug_redacts_bearer_and_sensitive_headers() {
    let transport = McpTransport::StreamableHttp {
        url: "https://mcp.example/sse".to_string(),
        bearer_token: Some("bearer-secret-token".to_string()),
        bearer_auth: None,
        headers: HashMap::from([
            (
                "Authorization".to_string(),
                "Bearer auth-secret".to_string(),
            ),
            ("x-api-key".to_string(), "api-secret".to_string()),
            ("x-trace-id".to_string(), "trace-123".to_string()),
        ]),
    };

    let debug = format!("{transport:?}");

    assert!(
        !debug.contains("bearer-secret-token"),
        "Debug leaks bearer token"
    );
    assert!(
        !debug.contains("auth-secret"),
        "Debug leaks Authorization header"
    );
    assert!(!debug.contains("api-secret"), "Debug leaks API key header");
    assert!(debug.contains("[REDACTED]"));
    assert!(debug.contains("trace-123"));
}

#[test]
fn stdio_transport_debug_redacts_sensitive_env_values() {
    let transport = McpTransport::Stdio {
        command: "server".to_string(),
        args: vec![],
        env: HashMap::from([
            ("API_TOKEN".to_string(), "env-secret".to_string()),
            ("RUST_LOG".to_string(), "debug".to_string()),
        ]),
    };

    let debug = format!("{transport:?}");

    assert!(
        !debug.contains("env-secret"),
        "Debug leaks sensitive env value"
    );
    assert!(debug.contains("[REDACTED]"));
    assert!(debug.contains("debug"));
}

#[test]
fn config_from_0_17_deserializes_with_new_defaults() {
    let json = serde_json::to_value(McpServerConfig::new(
        "fs",
        McpTransport::Stdio {
            command: "npx".into(),
            args: vec![],
            env: HashMap::new(),
        },
    ))
    .unwrap();
    let mut old = json;
    for key in [
        "form_elicitation",
        "protocol",
        "client_name",
        "client_version",
    ] {
        old.as_object_mut().unwrap().remove(key);
    }

    let config: McpServerConfig = serde_json::from_value(old).unwrap();

    assert!(!config.form_elicitation);
    assert_eq!(config.protocol, McpProtocol::Legacy);
    assert_eq!(config.client_name, None);
    assert_eq!(config.client_version, None);
}

#[test]
fn form_elicitation_round_trips() {
    let config = McpServerConfig::new(
        "fs",
        McpTransport::Stdio {
            command: "npx".into(),
            args: vec![],
            env: HashMap::new(),
        },
    )
    .with_form_elicitation(true);

    let restored: McpServerConfig =
        serde_json::from_value(serde_json::to_value(&config).unwrap()).unwrap();

    assert!(restored.form_elicitation);
}

#[test]
fn protocol_and_client_info_deserialize() {
    let mut json = serde_json::to_value(McpServerConfig::new(
        "fs",
        McpTransport::Stdio {
            command: "npx".into(),
            args: vec![],
            env: HashMap::new(),
        },
    ))
    .unwrap();
    for (protocol, expected) in [
        ("stateless", McpProtocol::Stateless),
        ("auto", McpProtocol::Auto),
        ("legacy", McpProtocol::Legacy),
    ] {
        json["protocol"] = serde_json::json!(protocol);
        let config: McpServerConfig = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(config.protocol, expected);
    }

    let config = McpServerConfig::new(
        "fs",
        McpTransport::Stdio {
            command: "npx".into(),
            args: vec![],
            env: HashMap::new(),
        },
    )
    .with_protocol(McpProtocol::Stateless)
    .with_client_info("My Agent", "1.2.3");
    assert_eq!(config.protocol, McpProtocol::Stateless);
    assert_eq!(config.client_name.as_deref(), Some("My Agent"));
    assert_eq!(config.client_version.as_deref(), Some("1.2.3"));
}
