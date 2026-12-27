//! Error types for MCP operations.

use std::fmt;

use rmcp::transport::streamable_http_client::{HttpStatusError, StreamableHttpError};

use crate::connection::ResolverBackedSseHttpClientError;
use crate::elicitation::McpInputRequired;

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
    /// The server needs input before the tool call can finish, and no
    /// registered elicitation handler could answer it. Answer `input` and
    /// resend with [`McpConnection::call_tool_with_input`](crate::McpConnection::call_tool_with_input).
    InputRequired {
        server: String,
        tool: String,
        input: McpInputRequired,
    },
}

impl McpError {
    /// HTTP status of a rate-limited (429) or failed (5xx) Streamable HTTP
    /// request behind this error.
    #[must_use]
    pub fn http_status(&self) -> Option<u16> {
        self.http_status_error().map(|error| error.status)
    }

    /// Raw `Retry-After` header of the response behind [`Self::http_status`].
    #[must_use]
    pub fn retry_after(&self) -> Option<&str> {
        self.http_status_error()
            .and_then(|error| error.retry_after.as_deref())
    }

    /// JSON-RPC error code the server answered with, for example `-32021`
    /// when it requires a client capability that was not declared.
    #[must_use]
    pub fn json_rpc_code(&self) -> Option<i32> {
        let mut current = std::error::Error::source(self);
        while let Some(error) = current {
            match error.downcast_ref::<rmcp::service::ServiceError>() {
                Some(rmcp::service::ServiceError::McpError(data)) => return Some(data.code.0),
                _ => current = error.source(),
            }
        }
        None
    }

    fn http_status_error(&self) -> Option<&HttpStatusError> {
        let mut current = std::error::Error::source(self);
        while let Some(error) = current {
            let status = error
                .downcast_ref::<StreamableHttpError<reqwest::Error>>()
                .and_then(http_status_of)
                .or_else(|| {
                    error
                        .downcast_ref::<StreamableHttpError<ResolverBackedSseHttpClientError>>()
                        .and_then(http_status_of)
                })
                .or_else(|| error.downcast_ref::<HttpStatusError>());
            if status.is_some() {
                return status;
            }
            current = error.source();
        }
        None
    }
}

fn http_status_of<E: std::error::Error + Send + Sync + 'static>(
    error: &StreamableHttpError<E>,
) -> Option<&HttpStatusError> {
    match error {
        StreamableHttpError::HttpStatus(status) => Some(status),
        _ => None,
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
            Self::InputRequired {
                server,
                tool,
                input,
            } => {
                write!(
                    f,
                    "tool call '{tool}' on MCP server '{server}' needs input ({} request(s))",
                    input.elicitations.len()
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
            | Self::InputRequired { .. } => None,
        }
    }
}
