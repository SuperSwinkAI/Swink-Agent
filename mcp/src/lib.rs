#![forbid(unsafe_code)]
//! MCP (Model Context Protocol) integration for swink-agent.
//!
//! Provides connection management, tool discovery, and tool execution for
//! MCP servers. Discovered tools implement the `AgentTool` trait and can
//! be used alongside native tools in the agent loop.
//!
//! # Quick start
//!
//! ```ignore
//! use swink_agent_mcp::{McpManager, McpServerConfig, McpTransport};
//!
//! let configs = vec![
//!     McpServerConfig::new(
//!         "filesystem",
//!         McpTransport::Stdio {
//!             command: "npx".into(),
//!             args: vec!["-y".into(), "@modelcontextprotocol/server-filesystem".into()],
//!             env: Default::default(),
//!         },
//!     )
//!     .with_tool_prefix("fs"),
//! ];
//!
//! let mut mcp = McpManager::new(configs);
//! mcp.connect_all().await?;
//! let tools = mcp.tools();
//! ```
//!
//! # Tool calls that wait for a person
//!
//! A server may pause a tool call until a person answers a form (MCP form
//! elicitation). Declare support with
//! [`McpServerConfig::with_form_elicitation`], or let
//! [`McpManager::with_elicitation_handler`] declare it for every server. It
//! is declared only to servers connected with [`McpProtocol::Stateless`].
//!
//! - With an [`ElicitationHandler`], the call waits for the handler's answer,
//!   with no time limit, and then completes.
//! - Without one, [`McpConnection::call_tool`] returns
//!   [`McpError::InputRequired`] with a serializable [`PendingToolCall`]. In
//!   the agent loop the model gets an error result and the host gets an
//!   `AgentEvent::Custom` named `mcp_input_required` whose payload is that
//!   pending call. Answer it later with [`McpManager::resume_tool_call`].
//!
//! The library never answers a form itself.
//!
//! # Protocol mode
//!
//! [`McpProtocol::Legacy`] (the default) uses the `initialize` handshake.
//! [`McpProtocol::Stateless`] uses the `2026-07-28` protocol, which servers
//! need in order to pause a tool call. [`McpProtocol::Auto`] probes for it.
//!
//! # HTTP failures
//!
//! [`McpError::http_failure`] gives the status and the `Retry-After` or
//! `WWW-Authenticate` header of a rejected request, where `rmcp` keeps them.
//!
//! # `rmcp` insulation
//!
//! The public API exposes only owned types ([`McpToolInfo`],
//! `swink_agent::AgentToolResult`, …) — no `rmcp` type appears in public
//! signatures, so an `rmcp` major version bump cannot force a semver-major
//! bump on this crate. The single deliberate exception is
//! [`McpServiceHandle::from_rmcp`], which wraps an externally managed `rmcp`
//! service; see its stability note.
/// Ensure a process-wide default rustls crypto provider is installed.
///
/// The workspace builds reqwest with `rustls-no-provider` (#1110), so a
/// `reqwest::Client` cannot be constructed — including the one rmcp's
/// streamable-HTTP transport builds internally — until a process default
/// [`rustls::crypto::CryptoProvider`] exists. Installs ring; idempotent —
/// an already-installed provider (e.g. a host's aws-lc-rs for FIPS) wins.
pub(crate) fn ensure_default_crypto_provider() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
}

mod config;
mod connection;
mod convert;
mod elicitation;
mod error;
pub mod event;
mod manager;
mod tool;
mod tool_info;

pub use config::{
    DEFAULT_CONNECT_TIMEOUT_MS, DEFAULT_DISCOVERY_TIMEOUT_MS, McpProtocol, McpServerConfig,
    McpTransport, SseBearerAuth, ToolFilter,
};
pub use connection::{McpConnection, McpConnectionStatus, McpServiceHandle};
pub use elicitation::{
    ElicitationChoice, ElicitationField, ElicitationHandler, ElicitationRequest,
    ElicitationResponse, PendingToolCall, ToolCallOutcome,
};
pub use error::{HttpFailure, McpError};
pub use manager::McpManager;
pub use tool::McpTool;
pub use tool_info::McpToolInfo;
