//! Error types for MCP operations.

use std::fmt;

use crate::elicitation::PendingToolCall;

/// HTTP detail of a request the server rejected.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpFailure {
    /// HTTP status: 429, 5xx, 401 or 403.
    pub status: u16,
    /// Raw `Retry-After` value of a 429 or 5xx response.
    pub retry_after: Option<String>,
    /// Raw `WWW-Authenticate` value of a 401 or 403 response.
    pub www_authenticate: Option<String>,
}

/// Errors from MCP operations.
#[non_exhaustive]
#[derive(Debug)]
pub enum McpError {
    /// Failed to spawn subprocess for stdio transport.
    SpawnFailed {
        server: String,
        source: std::io::Error,
    },
    /// Failed to connect to MCP server.
    ConnectionFailed {
        server: String,
        reason: String,
        source: Option<Box<dyn std::error::Error + Send + Sync>>,
    },
    /// Tool name collision detected across servers.
    ToolNameCollision {
        name: String,
        server_a: String,
        server_b: String,
    },
    /// MCP server returned an error during tool call.
    ToolCallFailed {
        server: String,
        tool: String,
        reason: String,
        source: Option<Box<dyn std::error::Error + Send + Sync>>,
    },
    /// MCP protocol error (JSON-RPC level).
    ProtocolError {
        server: String,
        context: &'static str,
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// Duplicate server name detected in manager configuration.
    DuplicateServerName { name: String },
    /// The server paused the tool call until a person answers, and no
    /// elicitation handler is set. Store `pending` and resume it later.
    InputRequired { pending: Box<PendingToolCall> },
    /// The host answered the server's form with a decline or a cancel.
    ///
    /// Produced from the host's own answer only, never from a server reply.
    ElicitationDeclined { server: String, tool: String },
    /// The server refused the action because of a policy.
    ///
    /// Recognised only by the reason `AdminPolicyBlock` in the result's
    /// `_meta["google.com/error"]`. That shape is taken from Google's
    /// Workspace MCP guide and has not been verified against a live server;
    /// a policy block reported any other way is an ordinary tool error.
    ///
    /// `meta` is the result's whole `_meta` object.
    PolicyBlocked {
        server: String,
        tool: String,
        message: String,
        meta: serde_json::Value,
    },
    /// The server needs a capability the client did not declare (JSON-RPC
    /// error `-32021`). `message` is the server's text and `data` its error
    /// data, which names the capabilities under `requiredCapabilities`.
    MissingClientCapability {
        server: String,
        tool: String,
        message: String,
        data: Option<serde_json::Value>,
    },
    /// The server asked for input that is not a form (a URL, sampling, roots).
    UnsupportedInputRequest {
        server: String,
        tool: String,
        kind: &'static str,
    },
    /// The server kept asking for input beyond the round limit.
    InputRoundsExceeded {
        server: String,
        tool: String,
        max_rounds: usize,
    },
}

impl McpError {
    /// HTTP detail of the rejection that caused this error, if any.
    ///
    /// `Some` for HTTP 429 and 5xx (status, `retry_after`) and for a 401 or
    /// 403 that carried a `WWW-Authenticate` header (status,
    /// `www_authenticate`). `None` for every other failure, including other
    /// 4xx statuses.
    #[must_use]
    pub fn http_failure(&self) -> Option<HttpFailure> {
        std::error::Error::source(self).and_then(crate::connection::http_failure_in_chain)
    }
}

impl fmt::Display for McpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SpawnFailed { server, source } => {
                write!(f, "failed to spawn MCP server '{server}': {source}")
            }
            Self::ConnectionFailed { server, reason, .. } => {
                write!(f, "failed to connect to MCP server '{server}': {reason}")
            }
            Self::DuplicateServerName { name } => {
                write!(f, "duplicate MCP server name '{name}'")
            }
            Self::ToolNameCollision {
                name,
                server_a,
                server_b,
            } => {
                write!(
                    f,
                    "tool name '{name}' collides between servers '{server_a}' and '{server_b}'"
                )
            }
            Self::ToolCallFailed {
                server,
                tool,
                reason,
                ..
            } => {
                write!(
                    f,
                    "tool call '{tool}' failed on MCP server '{server}': {reason}"
                )
            }
            Self::ProtocolError {
                server,
                context,
                source,
            } => {
                write!(
                    f,
                    "protocol error with MCP server '{server}' during {context}: {source}"
                )
            }
            Self::InputRequired { pending } => {
                write!(
                    f,
                    "tool call '{}' on MCP server '{}' is waiting for a person's approval",
                    pending.tool_name, pending.server_name
                )
            }
            Self::ElicitationDeclined { server, tool } => {
                write!(
                    f,
                    "tool call '{tool}' on MCP server '{server}' was declined by the person asked to approve it"
                )
            }
            Self::PolicyBlocked {
                server,
                tool,
                message,
                ..
            } => {
                write!(
                    f,
                    "tool call '{tool}' on MCP server '{server}' was blocked by policy: {message}"
                )
            }
            Self::MissingClientCapability {
                server,
                tool,
                message,
                ..
            } => {
                write!(
                    f,
                    "tool call '{tool}' on MCP server '{server}' needs a client capability that was not declared: {message}"
                )
            }
            Self::UnsupportedInputRequest { server, tool, kind } => {
                write!(
                    f,
                    "tool call '{tool}' on MCP server '{server}' asked for unsupported input: {kind}"
                )
            }
            Self::InputRoundsExceeded {
                server,
                tool,
                max_rounds,
            } => {
                write!(
                    f,
                    "tool call '{tool}' on MCP server '{server}' still asked for input after {max_rounds} rounds"
                )
            }
        }
    }
}

impl std::error::Error for McpError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::SpawnFailed { source, .. } => Some(source),
            Self::ProtocolError { source, .. } => Some(source.as_ref()),
            Self::ConnectionFailed { source, .. } | Self::ToolCallFailed { source, .. } => source
                .as_deref()
                .map(|s| s as &(dyn std::error::Error + 'static)),
            Self::DuplicateServerName { .. }
            | Self::ToolNameCollision { .. }
            | Self::InputRequired { .. }
            | Self::ElicitationDeclined { .. }
            | Self::PolicyBlocked { .. }
            | Self::MissingClientCapability { .. }
            | Self::UnsupportedInputRequest { .. }
            | Self::InputRoundsExceeded { .. } => None,
        }
    }
}

#[cfg(test)]
#[path = "error_tests.rs"]
mod tests;
