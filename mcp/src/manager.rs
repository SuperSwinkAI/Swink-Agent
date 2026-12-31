//! Multi-server MCP orchestration.
//!
//! [`McpManager`] connects to multiple MCP servers, collects their tools with
//! optional name prefixing, detects name collisions, and exposes a flat list
//! of [`AgentTool`] implementations ready for use in an agent.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use futures::stream::{FuturesUnordered, StreamExt};
use swink_agent::{AgentEvent, AgentTool, CredentialResolver};
use tokio::sync::mpsc::UnboundedSender;
use tracing::warn;

use crate::config::McpServerConfig;
use crate::connection::McpConnection;
use crate::elicitation::{
    ElicitationHandler, ElicitationResponse, PendingToolCall, ToolCallOutcome,
};
use crate::error::McpError;
use crate::tool::McpTool;

/// Orchestrates connections to multiple MCP servers.
///
/// Provides a unified view of tools across all connected servers, handling
/// name prefixing and collision detection.
///
/// # Example
///
/// ```no_run
/// use swink_agent_mcp::{McpManager, McpServerConfig, McpTransport};
///
/// # async fn example() -> Result<(), swink_agent_mcp::McpError> {
/// let configs = vec![
///     McpServerConfig::new(
///         "fs",
///         McpTransport::Stdio {
///             command: "mcp-server-fs".into(),
///             args: vec![],
///             env: Default::default(),
///         },
///     )
///     .with_tool_prefix("fs"),
/// ];
///
/// let mut manager = McpManager::new(configs);
/// manager.connect_all().await?;
///
/// let tools = manager.tools();
/// // tools are ready to add to AgentOptions
/// # Ok(())
/// # }
/// ```
pub struct McpManager {
    configs: Vec<McpServerConfig>,
    connections: Vec<Arc<McpConnection>>,
    tools: Vec<Arc<dyn AgentTool>>,
    event_tx: Option<UnboundedSender<AgentEvent>>,
    credential_resolver: Option<Arc<dyn CredentialResolver>>,
    elicitation_handler: Option<Arc<dyn ElicitationHandler>>,
}

impl McpManager {
    /// Create a manager from server configurations.
    ///
    /// No connections are established until [`connect_all()`](Self::connect_all)
    /// is called.
    pub fn new(configs: Vec<McpServerConfig>) -> Self {
        Self {
            configs,
            connections: Vec::new(),
            tools: Vec::new(),
            event_tx: None,
            credential_resolver: None,
            elicitation_handler: None,
        }
    }

    /// Answer servers' forms with `handler` during tool calls.
    ///
    /// Form elicitation is declared to every server this manager connects,
    /// whatever [`McpServerConfig::form_elicitation`] says, and the handler
    /// is given to each connection. A server not configured with
    /// [`McpProtocol::Stateless`](crate::McpProtocol) is not told and does not ask.
    ///
    /// Connections passed to [`from_connections`](Self::from_connections) are
    /// already built and do not get the handler; a warning is logged. Attach
    /// it to each of them with [`McpConnection::with_elicitation_handler`]
    /// first.
    ///
    /// Servers may show the client name to the person answering, so set it
    /// with [`McpServerConfig::with_client_info`](McpServerConfig::with_client_info).
    #[must_use]
    pub fn with_elicitation_handler(mut self, handler: Arc<dyn ElicitationHandler>) -> Self {
        if !self.connections.is_empty() {
            warn!(
                "elicitation handler set on a manager built from existing connections; \
                 those connections will not use it"
            );
        }
        for config in &mut self.configs {
            config.form_elicitation = true;
        }
        self.elicitation_handler = Some(handler);
        self
    }

    /// Resume a paused tool call on the server named in `pending`.
    ///
    /// See [`McpConnection::resume_tool_call`].
    pub async fn resume_tool_call(
        &self,
        pending: &PendingToolCall,
        responses: HashMap<String, ElicitationResponse>,
    ) -> Result<ToolCallOutcome, McpError> {
        let connection = self
            .connections
            .iter()
            .find(|connection| connection.config.name == pending.server_name)
            .ok_or_else(|| McpError::ToolCallFailed {
                server: pending.server_name.clone(),
                tool: pending.tool_name.clone(),
                reason: "no connection to this MCP server".to_string(),
                source: None,
            })?;
        connection.resume_tool_call(pending, responses).await
    }

    /// Wire up an event channel for crash-detection notifications.
    ///
    /// When provided, each connection's monitor task will send
    /// `AgentEvent::McpServerDisconnected` on this sender when a transport
    /// closure is detected.
    #[must_use]
    pub fn with_event_tx(mut self, tx: UnboundedSender<AgentEvent>) -> Self {
        self.event_tx = Some(tx);
        self
    }

    /// Wire up a credential resolver for SSE bearer auth.
    #[must_use]
    pub fn with_credential_resolver(mut self, resolver: Arc<dyn CredentialResolver>) -> Self {
        self.credential_resolver = Some(resolver);
        self
    }

    /// Create a manager from pre-established connections.
    ///
    /// Wraps each connection in an `Arc`, creates `McpTool` wrappers for all
    /// discovered tools, and checks for name collisions. Useful for testing
    /// with in-process mock servers.
    pub fn from_connections(connections: Vec<McpConnection>) -> Result<Self, McpError> {
        validate_unique_server_names(connections.iter().map(|conn| conn.config.name.as_str()))?;

        let mut all_tools: Vec<(String, String, Arc<dyn AgentTool>)> = Vec::new();
        let mut arc_connections = Vec::with_capacity(connections.len());

        for connection in connections {
            let conn = Arc::new(connection);
            all_tools.extend(build_tools_for_connection(&conn));
            arc_connections.push(conn);
        }

        let tools = detect_collisions_and_collect(all_tools)?;

        Ok(Self {
            configs: Vec::new(),
            connections: arc_connections,
            tools,
            event_tx: None,
            credential_resolver: None,
            elicitation_handler: None,
        })
    }

    /// Connect to all configured servers, discover tools.
    ///
    /// Servers that fail to connect are logged and skipped; the remaining
    /// servers' tools are still available. Repeated calls replace the prior
    /// connection set instead of appending to it. Returns an error if duplicate
    /// server names are configured or if a tool name collision is detected
    /// across servers.
    pub async fn connect_all(&mut self) -> Result<(), McpError> {
        validate_unique_server_names(self.configs.iter().map(|config| config.name.as_str()))?;

        if !self.connections.is_empty() || !self.tools.is_empty() {
            self.shutdown().await;
        }

        let mut pending = self
            .configs
            .clone()
            .into_iter()
            .enumerate()
            .map(|(index, config)| {
                let credential_resolver = self.credential_resolver.clone();
                let event_tx = self.event_tx.clone();
                let handler = self.elicitation_handler.clone();
                async move {
                    let server_name = config.name.clone();
                    let result =
                        McpConnection::connect_with_resolver(config, credential_resolver, event_tx)
                            .await
                            .map(|connection| match handler {
                                Some(handler) => connection.with_elicitation_handler(handler),
                                None => connection,
                            });
                    (index, server_name, result)
                }
            })
            .collect::<FuturesUnordered<_>>();

        let mut connections = Vec::new();
        while let Some((index, server_name, result)) = pending.next().await {
            match result {
                Ok(connection) => connections.push((index, Arc::new(connection))),
                Err(e) => {
                    warn!(
                        server = %server_name,
                        error = %e,
                        "MCP server connection failed, continuing without this server"
                    );
                }
            }
        }

        connections.sort_by_key(|(index, _)| *index);
        let all_tools = connections
            .iter()
            .flat_map(|(_, conn)| build_tools_for_connection(conn))
            .collect();
        let connections = connections
            .into_iter()
            .map(|(_, conn)| conn)
            .collect::<Vec<_>>();

        let tools = match detect_collisions_and_collect(all_tools) {
            Ok(tools) => tools,
            Err(error) => {
                for conn in connections {
                    conn.shutdown().await;
                }
                return Err(error);
            }
        };

        self.connections = connections;
        self.tools = tools;
        Ok(())
    }

    /// Get all discovered tools as `Arc<dyn AgentTool>`.
    ///
    /// Tools are ready to be added to `AgentOptions.tools`.
    pub fn tools(&self) -> Vec<Arc<dyn AgentTool>> {
        self.tools.clone()
    }

    /// Disconnect all servers and clean up resources.
    pub async fn shutdown(&mut self) {
        self.tools.clear();

        for conn in self.connections.drain(..) {
            conn.shutdown().await;
        }
    }
}

impl Drop for McpManager {
    fn drop(&mut self) {
        self.tools.clear();
        self.connections.clear();
    }
}

impl std::fmt::Debug for McpManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpManager")
            .field("configs", &self.configs.len())
            .field("connections", &self.connections.len())
            .field("tools", &self.tools.len())
            .field("event_tx", &self.event_tx.is_some())
            .field("credential_resolver", &self.credential_resolver.is_some())
            .field("elicitation_handler", &self.elicitation_handler.is_some())
            .finish()
    }
}

fn validate_unique_server_names<'a>(
    names: impl IntoIterator<Item = &'a str>,
) -> Result<(), McpError> {
    let mut seen = HashSet::new();
    for name in names {
        if !seen.insert(name) {
            return Err(McpError::DuplicateServerName {
                name: name.to_string(),
            });
        }
    }
    Ok(())
}

/// Check for tool name collisions and return the flat tool list.
///
/// Each tool is tracked as `(name, server_name, tool)`. If two tools share
/// the same name from different servers, returns `McpError::ToolNameCollision`.
fn detect_collisions_and_collect(
    all_tools: Vec<(String, String, Arc<dyn AgentTool>)>,
) -> Result<Vec<Arc<dyn AgentTool>>, McpError> {
    let mut seen: HashMap<String, String> = HashMap::new();

    for (name, server, _) in &all_tools {
        if let Some(existing_server) = seen.get(name) {
            return Err(McpError::ToolNameCollision {
                name: name.clone(),
                server_a: existing_server.clone(),
                server_b: server.clone(),
            });
        }
        seen.insert(name.clone(), server.clone());
    }

    Ok(all_tools.into_iter().map(|(_, _, tool)| tool).collect())
}

fn build_tools_for_connection(
    conn: &Arc<McpConnection>,
) -> Vec<(String, String, Arc<dyn AgentTool>)> {
    let config = &conn.config;

    conn.discovered_tools
        .iter()
        .filter_map(|tool_info| {
            if let Some(ref filter) = config.tool_filter
                && !filter.matches(&tool_info.name)
            {
                return None;
            }

            let mcp_tool = McpTool::new(
                tool_info,
                config.tool_prefix.as_deref(),
                &config.name,
                config.requires_approval,
                Arc::clone(conn),
            );
            let name = mcp_tool.name().to_string();
            Some((
                name,
                config.name.clone(),
                Arc::new(mcp_tool) as Arc<dyn AgentTool>,
            ))
        })
        .collect()
}
